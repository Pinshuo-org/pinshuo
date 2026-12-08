//! 假界面辅助进程的可执行文件(只给测试用):`pinshuo-fake-ui-helper --listen <socket>`。
//! 用来测前端"拉起辅助进程"这一步(`UiClient` 的 `helper_path`),对应 C++ 的 `tests/fake-helper-main.cpp`(`fake-helper-server`)。
//!
//! 行为与 `tests/common/fake_helper.rs` 的 `FakeHelper` 一致(默认能力全开、对 Scene 回 SHOWN)。
//! 启动后在 `<socket>.pid` 里写自己的进程号(测试据此收拾),收到 SIGTERM 退出。
//! 另外在 `<socket>.info` 里写一份启动时的自我检查(测试据此确认它被拉起得干净):
//! `pid=`、`ppid=`、`sid=`,以及 exec 之后还开着的每个文件描述符 `fd=<号> <指向>`(在建任何运行时之前取)。

#[path = "../../tests/common/fake_helper.rs"]
mod fake_helper;

use std::io::Write;

fn describe_startup() -> String {
    let mut out = String::new();
    // SAFETY: 这三个调用没有前置条件。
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

    // 先挡住 SIGTERM,再建运行时:新线程继承这个屏蔽字,信号只会被下面的 sigwait 收到。
    // SAFETY: 标准的 sigset 用法,集合在栈上初始化后才使用。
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
    // SAFETY: set 已初始化;signal 是有效的输出位置。
    unsafe { libc::sigwait(&set, &mut signal) };
    drop(helper);
}
