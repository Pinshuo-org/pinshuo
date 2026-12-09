//! Windows 命名管道服务端(`winpipe`)的集成测试:真的管道、真的 `Server`、假 Gateway。
//! 只在 Windows 上编译。Linux 上的逻辑测试(`pipe_harness.rs`)走 TCP 回环,碰不到这里的安全设置和管道语义。
//!
//! 每个测试用唯一的管道名(`\\.\pipe\pinshuo-tsf-test-<pid>-<纳秒>-<序号>`),不碰真实的
//! `\\.\pipe\pinshuo-tsf-<SID>`。唯一的例外是单实例互斥量:它的名字在 `SingleInstance::acquire` 里写死,
//! 没法隔离,所以那个测试默认 `#[ignore]`,见文件末尾。
//!
//! 运行(Windows 上):`winpipe-<hash>.exe --test-threads=4`;加 `--nocapture` 能看到 DACL 的 SDDL 和"验证不了"的说明。
#![cfg(windows)]

mod common;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{wait_for, FakeGateway};
use pinshuo_tsf_ipc::{FromProxy, RenderState, ToProxy, MAX_FRAME_PAYLOAD, PROTOCOL_VERSION};
use pinshuo_tsf_proxy::gateway::TonicGateway;
use pinshuo_tsf_proxy::server::Server;
use pinshuo_tsf_proxy::winpipe::{current_user_sid, PipeListener, SingleInstance};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT};
use windows::Win32::Security::{DACL_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION, OBJECT_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_MODE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

const KEY_N: u32 = 'n' as u32;
const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_PIPE_BUSY: u32 = 231;

// ------------------------------------------------------------------ 小工具

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 断言带说明,失败时 panic。
fn check(ok: bool, what: &str) {
    assert!(ok, "CHECK FAILED: {what}");
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn unique_pipe_name() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!(r"\\.\pipe\pinshuo-tsf-test-{}-{}-{}", std::process::id(), nanos, COUNTER.fetch_add(1, Ordering::SeqCst))
}

/// 看门狗:测试挂住时(例如 `Server::stop` 卡死)整个进程以 99 退出并说明,不让 win01 上留一个不动的进程。
struct Watchdog(Arc<AtomicBool>);

impl Watchdog {
    fn new(what: &str, secs: u64) -> Watchdog {
        let done = Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        let what = what.to_string();
        std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(secs);
            while Instant::now() < until {
                if flag.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            eprintln!("WATCHDOG: test '{what}' did not finish in {secs}s; exiting with code 99");
            std::process::exit(99);
        });
        Watchdog(done)
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

// ------------------------------------------------------------------ 管道客户端(重叠 I/O,带超时)

#[derive(Debug, PartialEq, Eq)]
enum ReadEnd {
    Timeout,
    Closed,
}

struct Pipe {
    h: HANDLE,
    read_ev: HANDLE,
    write_ev: HANDLE,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.h);
            let _ = CloseHandle(self.read_ev);
            let _ = CloseHandle(self.write_ev);
        }
    }
}

/// 打开管道;`identification` 为真时和 DLL 的 `connect_to_proxy` 一样带 SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION。
/// 失败返回 Win32 错误码。
fn open_raw(name: &str, identification: bool) -> Result<HANDLE, u32> {
    let w = wide(name);
    let mut flags = FILE_FLAG_OVERLAPPED;
    if identification {
        flags |= SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
    }
    unsafe { CreateFileW(PCWSTR(w.as_ptr()), (GENERIC_READ | GENERIC_WRITE).0, FILE_SHARE_MODE(0), None, OPEN_EXISTING, flags, None) }
        .map_err(|e| (e.code().0 as u32) & 0xffff)
}

impl Pipe {
    fn from_handle(h: HANDLE) -> Pipe {
        unsafe {
            let read_ev = CreateEventW(None, true, false, PCWSTR::null()).expect("CreateEvent");
            let write_ev = CreateEventW(None, true, false, PCWSTR::null()).expect("CreateEvent");
            Pipe { h, read_ev, write_ev }
        }
    }

    /// 连接,管道忙(两个实例交接的瞬间)或还没创建时重试几秒。
    fn connect(name: &str, identification: bool) -> Result<Pipe, u32> {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match open_raw(name, identification) {
                Ok(h) => return Ok(Pipe::from_handle(h)),
                Err(e) if (e == ERROR_PIPE_BUSY || e == ERROR_FILE_NOT_FOUND) && Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => return Err(e),
            }
        }
    }

    fn write_all(&self, mut data: &[u8]) -> bool {
        while !data.is_empty() {
            let mut ov = OVERLAPPED { hEvent: self.write_ev, ..Default::default() };
            let mut n = 0u32;
            unsafe {
                let _ = ResetEvent(self.write_ev);
                if windows::Win32::Storage::FileSystem::WriteFile(self.h, Some(data), Some(&mut n), Some(&mut ov)).is_err() {
                    if GetLastError().0 != 997 {
                        return false; // 997 = ERROR_IO_PENDING
                    }
                    if WaitForSingleObject(self.write_ev, 3000) != WAIT_OBJECT_0 {
                        let _ = CancelIoEx(self.h, Some(&ov));
                        let _ = GetOverlappedResult(self.h, &ov, &mut n, true);
                        return false;
                    }
                    if GetOverlappedResult(self.h, &ov, &mut n, false).is_err() {
                        return false;
                    }
                }
            }
            data = &data[n as usize..];
        }
        true
    }

    fn read_some(&self, buf: &mut [u8], timeout_ms: u32) -> Result<usize, ReadEnd> {
        let mut ov = OVERLAPPED { hEvent: self.read_ev, ..Default::default() };
        let mut n = 0u32;
        unsafe {
            let _ = ResetEvent(self.read_ev);
            if windows::Win32::Storage::FileSystem::ReadFile(self.h, Some(buf), Some(&mut n), Some(&mut ov)).is_err() {
                if GetLastError().0 != 997 {
                    return Err(ReadEnd::Closed);
                }
                if WaitForSingleObject(self.read_ev, timeout_ms) != WAIT_OBJECT_0 {
                    let _ = CancelIoEx(self.h, Some(&ov));
                    let _ = GetOverlappedResult(self.h, &ov, &mut n, true);
                    return Err(ReadEnd::Timeout);
                }
                if GetOverlappedResult(self.h, &ov, &mut n, false).is_err() {
                    return Err(ReadEnd::Closed);
                }
            }
        }
        if n == 0 {
            Err(ReadEnd::Closed)
        } else {
            Ok(n as usize)
        }
    }

    fn read_exact(&self, dst: &mut [u8], timeout_ms: u32) -> Result<(), ReadEnd> {
        let mut got = 0;
        while got < dst.len() {
            got += self.read_some(&mut dst[got..], timeout_ms)?;
        }
        Ok(())
    }

    fn read_frame(&self, timeout_ms: u32) -> Result<Vec<u8>, ReadEnd> {
        let mut header = [0u8; 4];
        self.read_exact(&mut header, timeout_ms)?;
        let len = u32::from_le_bytes(header);
        if len == 0 || len > MAX_FRAME_PAYLOAD {
            return Err(ReadEnd::Closed);
        }
        let mut payload = vec![0u8; len as usize];
        self.read_exact(&mut payload, timeout_ms)?;
        Ok(payload)
    }

    /// 对端关闭了这条连接吗?读到数据算"没关"(协议防线的用例里代理不该再回话)。
    fn closed_within(&self, ms: u32) -> bool {
        let mut b = [0u8; 1];
        matches!(self.read_some(&mut b, ms), Err(ReadEnd::Closed))
    }
}

#[derive(Debug, Default)]
struct Reply {
    eaten: bool,
    renders: Vec<RenderState>,
    commits: Vec<String>,
}

/// 完成了 Hello/HelloAck 的客户端。
struct Client(Pipe);

impl Client {
    fn connect(name: &str) -> Client {
        Client::connect_with(name, true)
    }

    fn connect_with(name: &str, identification: bool) -> Client {
        let pipe = Pipe::connect(name, identification).unwrap_or_else(|e| panic!("cannot connect to {name}: Win32 error {e}"));
        let c = Client(pipe);
        c.send(&ToProxy::Hello { version: PROTOCOL_VERSION, instance: 7, pid: std::process::id() });
        check(c.read() == Some(FromProxy::HelloAck { version: PROTOCOL_VERSION, gateway_ok: true }), "Hello gets a HelloAck");
        c
    }

    fn send(&self, m: &ToProxy) {
        check(self.0.write_all(&m.encode()), "write to the pipe");
    }

    fn read(&self) -> Option<FromProxy> {
        let payload = self.0.read_frame(3000).ok()?;
        FromProxy::decode(&payload)
    }

    fn request(&self, m: &ToProxy) -> Option<Reply> {
        self.send(m);
        let mut r = Reply::default();
        loop {
            match self.read()? {
                FromProxy::Render(s) => r.renders.push(s),
                FromProxy::Commit(t) => r.commits.push(t),
                FromProxy::KeyReply { eaten } => {
                    r.eaten = eaten;
                    return Some(r);
                }
                FromProxy::HelloAck { .. } => return None,
            }
        }
    }

    fn key(&self, keysym: u32, probe: bool) -> Option<Reply> {
        self.request(&ToProxy::Key { keysym, mods: 0, release: false, probe })
    }
}

// ------------------------------------------------------------------ 测试环境:假 Gateway + 真的代理(命名管道)

struct WinEnv {
    gw: FakeGateway,
    server: Option<Server>,
    name: String,
    _watchdog: Watchdog,
}

impl WinEnv {
    fn new(test: &str) -> WinEnv {
        let watchdog = Watchdog::new(test, 60);
        let gw = FakeGateway::start();
        let gateway = TonicGateway::connect(&gw.target(), Duration::from_millis(700)).expect("connect gateway");
        let name = unique_pipe_name();
        let listener = match PipeListener::create(&name) {
            Ok(l) => l,
            Err(e) => panic!("PipeListener::create({name}) failed: {e}"),
        };
        let server = Server::start_with_symbols(listener, Arc::new(gateway), Arc::new(pinshuo_symbols::SymbolMode::default));
        WinEnv { gw, server: Some(server), name, _watchdog: watchdog }
    }

    fn client(&self) -> Client {
        Client::connect(&self.name)
    }

    /// 一个全新的连接仍然能完成 Hello 并回答探测键:代理没被前一个坏连接弄死。
    fn assert_still_serving(&self, after: &str) {
        let c = self.client();
        let r = c.key(KEY_N, true);
        check(r.is_some_and(|r| r.eaten), &format!("after {after}: a fresh connection still gets a probe answer"));
    }
}

impl Drop for WinEnv {
    fn drop(&mut self) {
        if let Some(mut s) = self.server.take() {
            s.stop();
        }
    }
}

// ------------------------------------------------------------------ SDDL 取回与解析

fn sddl_of(h: HANDLE, info: OBJECT_SECURITY_INFORMATION) -> String {
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let rc = GetSecurityInfo(h, SE_KERNEL_OBJECT, info, None, None, None, None, Some(&mut sd));
        assert_eq!(rc.0, 0, "GetSecurityInfo failed with Win32 error {}", rc.0);
        let mut text = PWSTR::null();
        ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, info, &mut text, None).expect("ConvertSecurityDescriptorToStringSecurityDescriptor");
        let s = text.to_string().expect("SDDL is valid UTF-16");
        let _ = LocalFree(Some(HLOCAL(text.0 as *mut _)));
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        s
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Ace {
    kind: String,
    rights: String,
    sid: String,
}

/// 取出 `section`("D:" 或 "S:")里的括号 ACE。SDDL 里 ACE 是 `(类型;标志;权限;对象GUID;继承GUID;SID)`。
fn parse_aces(sddl: &str, section: &str) -> Vec<Ace> {
    let Some(start) = sddl.find(section) else { return Vec::new() };
    let rest = &sddl[start + section.len()..];
    // 到下一个节("D:"/"S:",在括号外)为止
    let mut depth = 0;
    let mut end = rest.len();
    let b = rest.as_bytes();
    for i in 0..b.len() {
        match b[i] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            b'D' | b'S' if depth == 0 && i + 1 < b.len() && b[i + 1] == b':' => {
                end = i;
                break;
            }
            _ => {}
        }
    }
    let rest = &rest[..end];
    let mut aces = Vec::new();
    let mut cur = String::new();
    let mut depth = 0;
    for ch in rest.chars() {
        match ch {
            '(' => {
                depth += 1;
                cur.clear();
            }
            ')' => {
                depth -= 1;
                let f: Vec<&str> = cur.split(';').collect();
                if f.len() >= 6 {
                    aces.push(Ace { kind: f[0].to_string(), rights: f[2].to_string(), sid: f[5].to_string() });
                }
            }
            c if depth > 0 => cur.push(c),
            _ => {}
        }
    }
    aces
}

// ================================================================== 测试

/// 1. 监听真的起来了:连得上,Hello/HelloAck 往返,一个请求能走完整条链(管道 → 代理 → 假 Gateway → 回管道)。
#[test]
fn listens_and_answers_hello() {
    let env = WinEnv::new("listens_and_answers_hello");
    env.gw.push_open_session("tsf-w1");
    env.gw.push_composing("n", &["那", "哪"]);
    let c = env.client(); // connect() 内部已断言 HelloAck{version, gateway_ok}
    let r = c.key(KEY_N, false).expect("a reply to the key");
    check(r.eaten, "letter n is eaten");
    check(r.renders.last().is_some_and(|s| s.composing && s.preedit == "n" && s.candidates == ["那", "哪"]), "the Gateway's page comes back through the pipe");
    check(env.gw.count("OpenSession") == 1 && env.gw.count("PinyinKey") == 1, "the request reached the Gateway");
}

/// 2a. 首实例抢占:同名管道已有监听器时,第二个 `PipeListener::create` 必须失败(FILE_FLAG_FIRST_PIPE_INSTANCE)。
/// 释放第一个之后同名再创建能成功,说明失败是因为名字被占,不是别的原因。
#[test]
fn second_listener_on_same_name_is_refused() {
    let _w = Watchdog::new("second_listener_on_same_name_is_refused", 30);
    let name = unique_pipe_name();
    let first = PipeListener::create(&name).unwrap_or_else(|e| panic!("first create failed: {e}"));
    match PipeListener::create(&name) {
        Ok(_) => panic!("CHECK FAILED: a second listener was created on a name that is already served"),
        Err(e) => check(e.contains("error 5"), &format!("the refusal is ERROR_ACCESS_DENIED (5), got: {e}")),
    }
    drop(first);
    check(PipeListener::create(&name).is_ok(), "after the first listener is gone the name can be served again");
}

/// 2b. 名字被别的程序抢先占了(冒充代理):`PipeListener::create` 同样必须失败,不能悄悄加入别人创建的管道。
#[test]
fn name_squatted_by_another_pipe_is_refused() {
    let _w = Watchdog::new("name_squatted_by_another_pipe_is_refused", 30);
    let name = unique_pipe_name();
    let w = wide(&name);
    let squatter = unsafe { CreateNamedPipeW(PCWSTR(w.as_ptr()), PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_WAIT, 255, 4096, 4096, 0, None) };
    check(squatter != INVALID_HANDLE_VALUE && !squatter.is_invalid(), "the test could create its own squatter pipe");
    match PipeListener::create(&name) {
        Ok(_) => panic!("CHECK FAILED: the proxy listener joined a pipe name that someone else had created first"),
        Err(e) => check(e.contains("error 5"), &format!("the refusal is ERROR_ACCESS_DENIED (5), got: {e}")),
    }
    unsafe {
        let _ = CloseHandle(squatter);
    }
    check(PipeListener::create(&name).is_ok(), "once the squatter is gone the name can be served");
}

/// 3. 管道的 DACL:只有当前用户和应用容器(AC)的允许项;没有 Everyone、匿名、已验证用户、Users、网络等。
#[test]
fn pipe_dacl_allows_only_current_user_and_app_containers() {
    let env = WinEnv::new("pipe_dacl");
    let c = Client::connect(&env.name);
    let sddl = sddl_of(c.0.h, DACL_SECURITY_INFORMATION);
    eprintln!("pipe SDDL (DACL): {sddl}");
    let aces = parse_aces(&sddl, "D:");
    check(!aces.is_empty(), &format!("the DACL has ACEs (a NULL or empty DACL is wrong): {sddl}"));

    let user = current_user_sid();
    let is_user = |s: &str| s == user;
    let is_ac = |s: &str| s == "AC" || s == "S-1-15-2-1";
    let allows: Vec<&Ace> = aces.iter().filter(|a| a.kind == "A").collect();

    let forbidden = ["WD", "S-1-1-0", "AN", "S-1-5-7", "AU", "S-1-5-11", "BU", "S-1-5-32-545", "IU", "S-1-5-4", "NU", "S-1-5-2", "BG", "S-1-5-32-546"];
    for a in &allows {
        check(!forbidden.contains(&a.sid.as_str()), &format!("no allow ACE for a broad group, found {a:?} in {sddl}"));
    }
    let user_ace = allows.iter().find(|a| is_user(&a.sid));
    check(user_ace.is_some(), &format!("an allow ACE for the current user {user} exists: {sddl}"));
    check(user_ace.is_some_and(|a| a.rights == "GA" || a.rights == "FA"), &format!("the current user has full access (GA/FA): {sddl}"));
    let ac_ace = allows.iter().find(|a| is_ac(&a.sid));
    check(ac_ace.is_some(), &format!("an allow ACE for app containers (AC) exists: {sddl}"));
    check(ac_ace.is_some_and(|a| a.rights != "GA" && a.rights != "FA"), &format!("app containers get less than full access: {sddl}"));
    check(allows.iter().all(|a| is_user(&a.sid) || is_ac(&a.sid)), &format!("nobody except the current user and AC is allowed: {sddl}"));
    check(allows.len() == 2, &format!("exactly two allow ACEs: {sddl}"));
}

/// 3b. 低完整性级别标签:低完整性的进程(沙箱里的 TSF 线程)也能写管道;没有这个标签它们被"禁止向上写"挡住。
#[test]
fn pipe_has_low_integrity_label() {
    let env = WinEnv::new("pipe_label");
    let c = Client::connect(&env.name);
    let sddl = sddl_of(c.0.h, LABEL_SECURITY_INFORMATION);
    eprintln!("pipe SDDL (label): {sddl}");
    let aces = parse_aces(&sddl, "S:");
    check(aces.iter().any(|a| a.kind == "ML" && a.sid == "LW"), &format!("a mandatory-label ACE for Low integrity exists: {sddl}"));
}

/// 4. 拒绝远程客户端(PIPE_REJECT_REMOTE_CLIENTS)。没有 API 能从客户端一侧读出这个标志位(GetNamedPipeInfo 不含它),
/// 所以只能间接验证:用 `\\<本机名>\pipe\...` 经 SMB 回环打开。结论分两种:
///   - 对照管道(同样的打开方式、没有该标志)能经回环打开,而代理的管道打不开 → 确证被拒绝;
///   - 对照管道也打不开(SMB 服务没开、回环被策略禁用等)→ **验证不了**,本测试打印说明后直接返回(不是通过的证据)。
/// 代理的管道若经回环能打开,测试失败。
#[test]
fn remote_loopback_open_is_refused_best_effort() {
    let env = WinEnv::new("remote_loopback");
    let host = std::env::var("COMPUTERNAME").unwrap_or_default();
    if host.is_empty() {
        eprintln!("INCONCLUSIVE: COMPUTERNAME is not set; cannot build a \\\\host\\pipe path");
        return;
    }
    let local_tail = |n: &str| n.trim_start_matches(r"\\.\pipe\").to_string();

    // 对照:没有 PIPE_REJECT_REMOTE_CLIENTS 的管道,经同样的路径能不能打开
    let control_name = unique_pipe_name();
    let cw = wide(&control_name);
    let control = unsafe { CreateNamedPipeW(PCWSTR(cw.as_ptr()), PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED, PIPE_TYPE_BYTE | PIPE_WAIT, 4, 4096, 4096, 0, None) };
    check(!control.is_invalid(), "the test could create its control pipe");
    let control_remote = format!(r"\\{}\pipe\{}", host, local_tail(&control_name));
    let control_open = open_raw(&control_remote, true);
    unsafe {
        let _ = CloseHandle(control);
    }
    match control_open {
        Ok(h) => unsafe {
            let _ = CloseHandle(h);
        },
        Err(e) => {
            eprintln!("INCONCLUSIVE: a pipe WITHOUT the reject flag cannot be opened through {control_remote} either (Win32 error {e}); the SMB loopback is unavailable here, so the rejection cannot be verified");
            return;
        }
    }

    let proxy_remote = format!(r"\\{}\pipe\{}", host, local_tail(&env.name));
    match open_raw(&proxy_remote, true) {
        Ok(h) => {
            unsafe {
                let _ = CloseHandle(h);
            }
            panic!("CHECK FAILED: the proxy pipe was reachable through the network path {proxy_remote} (PIPE_REJECT_REMOTE_CLIENTS is not in effect)");
        }
        Err(e) => eprintln!("confirmed: the proxy pipe is refused through {proxy_remote} (Win32 error {e}) while the control pipe was reachable"),
    }
}

/// 5. 协议防线:坏帧只让那一条连接断开,代理继续服务下一个连接。
#[test]
fn malformed_input_closes_only_that_connection() {
    let env = WinEnv::new("malformed_input");
    let raw = |bytes: &[u8]| -> Pipe {
        let p = Pipe::connect(&env.name, true).expect("connect");
        check(p.write_all(bytes), "write malformed bytes");
        p
    };

    // 长度超过上限
    let p = raw(&(MAX_FRAME_PAYLOAD + 1).to_le_bytes());
    check(p.closed_within(3000), "a frame length above MAX_FRAME_PAYLOAD closes the connection");
    env.assert_still_serving("an oversize frame length");

    // 长度 0
    let p = raw(&0u32.to_le_bytes());
    check(p.closed_within(3000), "a zero frame length closes the connection");
    env.assert_still_serving("a zero frame length");

    // 未知消息类型
    let p = raw(&[1, 0, 0, 0, 0x7f]);
    check(p.closed_within(3000), "an unknown message type closes the connection");
    env.assert_still_serving("an unknown message type");

    // 代理方向的消息类型从 DLL 一侧发来
    let p = raw(&FromProxy::HelloAck { version: PROTOCOL_VERSION, gateway_ok: true }.encode());
    check(p.closed_within(3000), "a proxy-to-DLL message type sent by the client closes the connection");
    env.assert_still_serving("a wrong-direction message");

    // 协议版本不对的 Hello
    let p = raw(&ToProxy::Hello { version: PROTOCOL_VERSION + 1, instance: 1, pid: 1 }.encode());
    check(p.closed_within(3000), "a Hello with another protocol version closes the connection");
    env.assert_still_serving("a Hello with a wrong version");

    // 半截帧:声明 100 字节只给 10 字节,然后断开
    let mut half = 100u32.to_le_bytes().to_vec();
    half.extend_from_slice(&[0x02; 10]);
    let p = raw(&half);
    drop(p);
    env.assert_still_serving("a half frame followed by a disconnect");

    check(env.gw.count("OpenSession") == 0, "none of the malformed connections opened a Gateway session");
}

/// 6. 客户端突然断开(不发 Bye):先 Reset 再 CloseSession,监听器仍然工作。
#[test]
fn abrupt_disconnect_cleans_up_and_listener_survives() {
    let env = WinEnv::new("abrupt_disconnect");
    let gw = &env.gw;
    gw.push_open_session("tsf-drop");
    gw.push_composing("n", &["那"]);
    gw.push_reset_ok();
    gw.push_close_session();
    {
        let c = env.client();
        let r = c.key(KEY_N, false);
        check(r.is_some_and(|r| r.eaten), "a composition is open");
        // 不发 Bye:丢掉句柄就是断开
    }
    check(wait_for(|| gw.count("CloseSession") == 1, 5000), "the proxy closes the session after the pipe is dropped");
    let (mut reset_seq, mut close_seq) = (0, 0);
    for c in gw.calls() {
        match c.method {
            "PinyinReset" => reset_seq = c.seq,
            "CloseSession" => close_seq = c.seq,
            _ => {}
        }
    }
    check(gw.count("PinyinReset") == 1 && reset_seq < close_seq, "the open composition is reset before the session is closed");
    env.assert_still_serving("an abrupt disconnect");
}

/// 7. 两条并发连接互不串扰;一条断开不影响另一条。
#[test]
fn two_concurrent_connections_do_not_interfere() {
    let env = WinEnv::new("two_connections");
    let gw = &env.gw;
    gw.push_open_session("tsf-a");
    gw.push_open_session("tsf-b");
    gw.push_composing("a", &["啊"]);
    gw.push_composing("b", &["不"]);
    gw.push_reset_ok();
    gw.push_close_session();
    let a = env.client();
    let b = env.client();
    let ra = a.key('a' as u32, false).expect("reply A");
    let rb = b.key('b' as u32, false).expect("reply B");
    check(ra.renders.last().is_some_and(|s| s.preedit == "a" && s.candidates == ["啊"]), "connection A sees its own preedit and candidates");
    check(rb.renders.last().is_some_and(|s| s.preedit == "b" && s.candidates == ["不"]), "connection B sees its own preedit and candidates");
    check(gw.count("OpenSession") == 2, "two sessions are opened");
    let sessions: Vec<String> = gw.calls().into_iter().filter(|c| c.method == "PinyinKey").map(|c| c.session_id).collect();
    check(sessions == ["tsf-a", "tsf-b"], &format!("each PinyinKey carries its own connection's session id, got {sessions:?}"));

    drop(a);
    check(wait_for(|| gw.count("CloseSession") == 1, 5000), "dropping A closes A's session");
    let rb2 = b.key(KEY_N, true);
    check(rb2.is_some_and(|r| r.eaten), "B is unaffected: it is still composing and answers a probe");
}

/// 9. 和 DLL 一样用 SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION 打开时,完整的按键往返仍然可用。
/// (别的测试的客户端默认也这样打开;这里单独把它作为被测对象,并确认不带 SQOS 的普通打开同样能通。)
#[test]
fn identification_level_client_works() {
    let env = WinEnv::new("identification_level");
    env.gw.push_open_session("tsf-ident");
    env.gw.push_composing("n", &["那"]);
    let c = Client::connect_with(&env.name, true);
    let r = c.key(KEY_N, false).expect("reply");
    check(r.eaten && r.renders.last().is_some_and(|s| s.preedit == "n"), "a full key round trip works at SECURITY_IDENTIFICATION");
    let plain = Client::connect_with(&env.name, false);
    check(plain.key(KEY_N, true).is_some_and(|r| r.eaten), "a client opened without SQOS flags also works");
}

/// 10. 停止服务后管道名释放:新的客户端连不上,同名可以重新监听。
#[test]
fn stopping_the_server_releases_the_pipe_name() {
    let _w = Watchdog::new("stopping_the_server", 30);
    let gw = FakeGateway::start();
    let gateway = TonicGateway::connect(&gw.target(), Duration::from_millis(700)).expect("connect gateway");
    let name = unique_pipe_name();
    let mut server = Server::start_with_symbols(PipeListener::create(&name).expect("create"), Arc::new(gateway), Arc::new(pinshuo_symbols::SymbolMode::default));
    {
        let c = Client::connect(&name);
        check(c.key(KEY_N, true).is_some_and(|r| r.eaten), "the server answers before stop");
    }
    server.stop();
    drop(server);
    check(wait_for(|| Pipe::connect(&name, true).is_err(), 3000), "after stop nobody serves the pipe name any more");
    check(PipeListener::create(&name).is_ok(), "the name can be listened on again after stop");
}

/// 8. 单实例互斥量:同一进程内第二次 `acquire` 返回 `None`;释放后可再次获得。
///
/// **未能隔离测试**:互斥量名 `Local\pinshuo-tsf-proxy-<SID>` 在 `SingleInstance::acquire` 里写死,这个测试会占用真实的互斥量。
/// 真代理在跑时,`acquire` 本来就返回 `None`,真代理若在测试持有期间启动会静默退出。所以默认忽略;
/// 要跑:确认没有 pinshuo-proxy 在运行,然后 `winpipe-tests.exe --ignored single_instance`。
#[test]
#[ignore = "uses the hard-coded real mutex name; run explicitly with --ignored when no proxy is running"]
fn single_instance_mutex_is_exclusive() {
    let first = match SingleInstance::acquire() {
        Some(g) => g,
        None => {
            eprintln!("INCONCLUSIVE: the mutex is already held (a real proxy is running?); nothing was changed");
            return;
        }
    };
    check(SingleInstance::acquire().is_none(), "a second acquire in the same session is refused while the first guard lives");
    drop(first);
    let again = SingleInstance::acquire();
    check(again.is_some(), "after the guard is dropped the mutex can be acquired again");
}

// ------------------------------------------------------------------ 解析器自检(只依赖字符串,保证上面的断言读得对)

#[test]
fn sddl_parser_reads_the_expected_shape() {
    let aces = parse_aces("D:(A;;FA;;;S-1-5-21-1-2-3-1001)(A;;GRGW;;;AC)S:(ML;;NW;;;LW)", "D:");
    assert_eq!(
        aces,
        vec![
            Ace { kind: "A".into(), rights: "FA".into(), sid: "S-1-5-21-1-2-3-1001".into() },
            Ace { kind: "A".into(), rights: "GRGW".into(), sid: "AC".into() }
        ]
    );
    let label = parse_aces("D:(A;;FA;;;S-1-5-21-1-2-3-1001)S:(ML;;NW;;;LW)", "S:");
    assert_eq!(label, vec![Ace { kind: "ML".into(), rights: "NW".into(), sid: "LW".into() }]);
    let wide_open = parse_aces("D:(A;;GA;;;WD)", "D:");
    assert_eq!(wide_open[0].sid, "WD");
    assert!(parse_aces("D:", "D:").is_empty());
}
