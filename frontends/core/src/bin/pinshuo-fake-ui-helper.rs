//! Executable of the fake UI helper process (for tests only): `pinshuo-fake-ui-helper --listen <socket>`.
//! Used to test the frontend's "launch the helper process" step (`UiClient`'s `helper_path`); corresponds to the C++ `tests/fake-helper-main.cpp` (`fake-helper-server`).
//!
//! Behaves the same as `FakeHelper` in `tests/common/fake_helper.rs` (all capabilities enabled by default, answers SHOWN to Scene).
//! After startup it writes its own process id to `<socket>.pid` (tests use it to clean up) and exits on SIGTERM.
//! It also writes a self-check taken at startup to `<socket>.info` (tests use it to confirm it was launched cleanly):
//! `pid=`, `ppid=`, `sid=`, and every file descriptor still open after exec as `fd=<number> <target>` (taken before any runtime is built).

#[path = "../../tests/common/fake_helper.rs"]
mod fake_helper;

use std::io::Write;

fn describe_startup() -> String {
    let mut out = String::new();
    // SAFETY: these three calls have no preconditions.
    let (pid, ppid, sid) = unsafe { (libc::getpid(), libc::getppid(), libc::getsid(0)) };
    out.push_str(&format!("pid={pid}\nppid={ppid}\nsid={sid}\n"));
    if let Ok(entries) = std::fs::read_dir("/proc/self/fd") {
        for entry in entries.flatten() {
            let target = std::fs::read_link(entry.path()).map(|p| p.display().to_string()).unwrap_or_default();
            out.push_str(&format!("fd={} {}\n", entry.file_name().to_string_lossy(), target));
        }
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut socket = None;
    let mut i = 1;
    while i + 1 < args.len() {
        if args[i] == "--listen" {
            socket = Some(args[i + 1].clone());
        }
        i += 1;
    }
    let Some(socket) = socket else { std::process::exit(2) };

    let info = describe_startup();

    // Block SIGTERM first, before building the runtime: new threads inherit this signal mask, so the signal is received only by the sigwait below.
    // SAFETY: standard sigset usage; the set is used only after it is initialized on the stack.
    let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
    unsafe {
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }

    let Some(helper) = fake_helper::FakeHelper::start(std::path::Path::new(&socket)) else { std::process::exit(1) };
    let _ = std::fs::File::create(format!("{socket}.info")).and_then(|mut f| f.write_all(info.as_bytes()));
    let _ = std::fs::write(format!("{socket}.pid"), format!("{}\n", std::process::id()));

    let mut signal = 0;
    // SAFETY: set is initialized; signal is a valid output location.
    unsafe { libc::sigwait(&set, &mut signal) };
    drop(helper);
}
