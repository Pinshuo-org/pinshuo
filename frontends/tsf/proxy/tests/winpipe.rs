//! Integration tests for the Windows named pipe server (`winpipe`): real pipe, real `Server`, fake Gateway.
//! Compiled only on Windows. The logic tests on Linux (`pipe_harness.rs`) go over TCP loopback and cannot reach the security settings and pipe semantics here.
//!
//! Each test uses a unique pipe name (`\\.\pipe\pinshuo-tsf-test-<pid>-<nanos>-<seq>`), and does not touch the real
//! `\\.\pipe\pinshuo-tsf-<SID>`. The only exception is the single-instance mutex: its name is hard-coded in `SingleInstance::acquire`,
//! so it cannot be isolated; that test is `#[ignore]` by default, see the end of the file.
//!
//! Run (on Windows): `winpipe-<hash>.exe --test-threads=4`; add `--nocapture` to see the DACL's SDDL and the "cannot verify" notes.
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

// ------------------------------------------------------------------ Small helpers

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Assertion with a message; panics on failure.
fn check(ok: bool, what: &str) {
    assert!(ok, "CHECK FAILED: {what}");
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn unique_pipe_name() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!(r"\\.\pipe\pinshuo-tsf-test-{}-{}-{}", std::process::id(), nanos, COUNTER.fetch_add(1, Ordering::SeqCst))
}

/// Watchdog: if a test hangs (e.g. `Server::stop` gets stuck), the whole process exits with 99 and an explanation, so no stuck process is left behind on win01.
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

// ------------------------------------------------------------------ Pipe client (overlapped I/O, with timeout)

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

/// Opens the pipe; when `identification` is true, it does the same as the DLL's `connect_to_proxy`: SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION.
/// On failure returns the Win32 error code.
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

    /// Connects; if the pipe is busy (the instant two instances hand over) or not yet created, retries for a few seconds.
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

    /// Has the peer closed this connection? Data read counts as "not closed" (in the protocol-defense case the proxy should not reply again).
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

/// A client that has completed Hello/HelloAck.
struct Client(Pipe);

impl Client {
    fn connect(name: &str) -> Client {
        Client::connect_with(name, true)
    }

    fn connect_with(name: &str, identification: bool) -> Client {
        let pipe = Pipe::connect(name, identification).unwrap_or_else(|e| panic!("cannot connect to {name}: Win32 error {e}"));
        let c = Client(pipe);
        c.send(&ToProxy::Hello { version: PROTOCOL_VERSION, instance: 7, pid: std::process::id(), features: 0 });
        check(c.read() == Some(FromProxy::HelloAck { version: PROTOCOL_VERSION, gateway_ok: true, features: 0 }), "Hello gets a HelloAck");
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
                FromProxy::HelloAck { .. } | FromProxy::Voice { .. } | FromProxy::VoiceKeyName(_) => return None,
            }
        }
    }

    fn key(&self, keysym: u32, probe: bool) -> Option<Reply> {
        self.request(&ToProxy::Key { keysym, mods: 0, release: false, probe })
    }
}

// ------------------------------------------------------------------ Test environment: fake Gateway + real proxy (named pipe)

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

    /// A fresh connection can still complete Hello and answer the probe key: the proxy was not killed by the previous bad connection.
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

// ------------------------------------------------------------------ SDDL retrieval and parsing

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

/// Extracts the parenthesized ACEs from `section` ("D:" or "S:"). In SDDL an ACE is `(type;flags;rights;object GUID;inherit GUID;SID)`.
fn parse_aces(sddl: &str, section: &str) -> Vec<Ace> {
    let Some(start) = sddl.find(section) else { return Vec::new() };
    let rest = &sddl[start + section.len()..];
    // Up to the next section ("D:"/"S:", outside the parentheses)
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

// ================================================================== Tests

/// 1. The listener is really up: connects, Hello/HelloAck round trip, and one request goes through the whole chain (pipe → proxy → fake Gateway → back to the pipe).
#[test]
fn listens_and_answers_hello() {
    let env = WinEnv::new("listens_and_answers_hello");
    env.gw.push_open_session("tsf-w1");
    env.gw.push_composing("n", &["那", "哪"]);
    let c = env.client(); // connect() already asserts HelloAck{version, gateway_ok} internally
    let r = c.key(KEY_N, false).expect("a reply to the key");
    check(r.eaten, "letter n is eaten");
    check(r.renders.last().is_some_and(|s| s.composing && s.preedit == "n" && s.candidates == ["那", "哪"]), "the Gateway's page comes back through the pipe");
    check(env.gw.count("OpenSession") == 1 && env.gw.count("PinyinKey") == 1, "the request reached the Gateway");
}

/// 2a. First-instance preemption: when a listener with the same name already exists, a second `PipeListener::create` must fail (FILE_FLAG_FIRST_PIPE_INSTANCE).
/// After releasing the first, creating the same name again succeeds, showing the failure was because the name was taken and not for another reason.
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

/// 2b. The name was taken first by another program (impersonating the proxy): `PipeListener::create` must also fail, and must not quietly join a pipe someone else created.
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

/// 3. Pipe DACL: only allow entries for the current user and app containers (AC); no Everyone, anonymous, authenticated users, Users, network, etc.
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

/// 3b. Low integrity-level label: low-integrity processes (TSF threads in a sandbox) can also write to the pipe; without this label they are blocked from "writing up".
#[test]
fn pipe_has_low_integrity_label() {
    let env = WinEnv::new("pipe_label");
    let c = Client::connect(&env.name);
    let sddl = sddl_of(c.0.h, LABEL_SECURITY_INFORMATION);
    eprintln!("pipe SDDL (label): {sddl}");
    let aces = parse_aces(&sddl, "S:");
    check(aces.iter().any(|a| a.kind == "ML" && a.sid == "LW"), &format!("a mandatory-label ACE for Low integrity exists: {sddl}"));
}

/// 4. Rejects remote clients (PIPE_REJECT_REMOTE_CLIENTS). No API lets the client side read this flag (GetNamedPipeInfo does not include it),
/// so it can only be checked indirectly: open via loopback over SMB with `\\<machine name>\pipe\...`. There are two outcomes:
///   - a control pipe (same way of opening, without that flag) opens over loopback but the proxy's pipe does not → the rejection is confirmed;
///   - the control pipe also cannot be opened (SMB service off, loopback disabled by policy, etc.) → **cannot verify**; this test prints the explanation and returns (this is not evidence of a pass).
/// If the proxy's pipe opens over loopback, the test fails.
#[test]
fn remote_loopback_open_is_refused_best_effort() {
    let env = WinEnv::new("remote_loopback");
    let host = std::env::var("COMPUTERNAME").unwrap_or_default();
    if host.is_empty() {
        eprintln!("INCONCLUSIVE: COMPUTERNAME is not set; cannot build a \\\\host\\pipe path");
        return;
    }
    let local_tail = |n: &str| n.trim_start_matches(r"\\.\pipe\").to_string();

    // Control: whether a pipe without PIPE_REJECT_REMOTE_CLIENTS can be opened via the same path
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

/// 5. Protocol defense: a bad frame disconnects only that one connection; the proxy keeps serving the next connection.
#[test]
fn malformed_input_closes_only_that_connection() {
    let env = WinEnv::new("malformed_input");
    let raw = |bytes: &[u8]| -> Pipe {
        let p = Pipe::connect(&env.name, true).expect("connect");
        check(p.write_all(bytes), "write malformed bytes");
        p
    };

    // Length over the limit
    let p = raw(&(MAX_FRAME_PAYLOAD + 1).to_le_bytes());
    check(p.closed_within(3000), "a frame length above MAX_FRAME_PAYLOAD closes the connection");
    env.assert_still_serving("an oversize frame length");

    // Length 0
    let p = raw(&0u32.to_le_bytes());
    check(p.closed_within(3000), "a zero frame length closes the connection");
    env.assert_still_serving("a zero frame length");

    // Unknown message type
    let p = raw(&[1, 0, 0, 0, 0x7f]);
    check(p.closed_within(3000), "an unknown message type closes the connection");
    env.assert_still_serving("an unknown message type");

    // A proxy-direction message type sent from the DLL side
    let p = raw(&FromProxy::HelloAck { version: PROTOCOL_VERSION, gateway_ok: true, features: 0 }.encode());
    check(p.closed_within(3000), "a proxy-to-DLL message type sent by the client closes the connection");
    env.assert_still_serving("a wrong-direction message");

    // Hello with the wrong protocol version
    let p = raw(&ToProxy::Hello { version: PROTOCOL_VERSION + 1, instance: 1, pid: 1, features: 0 }.encode());
    check(p.closed_within(3000), "a Hello with another protocol version closes the connection");
    env.assert_still_serving("a Hello with a wrong version");

    // Half frame: declares 100 bytes but sends only 10, then disconnects
    let mut half = 100u32.to_le_bytes().to_vec();
    half.extend_from_slice(&[0x02; 10]);
    let p = raw(&half);
    drop(p);
    env.assert_still_serving("a half frame followed by a disconnect");

    check(env.gw.count("OpenSession") == 0, "none of the malformed connections opened a Gateway session");
}

/// 6. The client disconnects abruptly (no Bye): Reset first, then CloseSession; the listener still works.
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
        // No Bye: dropping the handle is a disconnect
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

/// 7. Two concurrent connections do not interfere with each other; one disconnecting does not affect the other.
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

/// 9. When opened with SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION as the DLL does, a full key round trip still works.
/// (Other tests' clients also open this way by default; here it is made the object under test on its own, and it is confirmed that a plain open without SQOS also works.)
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

/// 10. After the server stops, the pipe name is released: a new client cannot connect, and the same name can be listened on again.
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

/// 8. Single-instance mutex: a second `acquire` in the same process returns `None`; it can be acquired again after release.
///
/// **Test not isolated**: the mutex name `Local\pinshuo-tsf-proxy-<SID>` is hard-coded in `SingleInstance::acquire`, so this test takes the real mutex.
/// While the real proxy is running, `acquire` already returns `None`; if the real proxy starts while the test holds it, it exits silently. So it is ignored by default;
/// to run: confirm no pinshuo-proxy is running, then `winpipe-tests.exe --ignored single_instance`.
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

// ------------------------------------------------------------------ Parser self-checks (depends only on strings, to make sure the assertions above are read correctly)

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
