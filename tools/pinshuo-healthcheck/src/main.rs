//! `pinshuo-healthcheck [--connect-only] [--timeout-ms N] <socket>`
//!
//! 退出码:0 健康;1 不健康;2 参数无效。用法见 lib.rs 和 deploy/README.md 的"健康检查"。

use std::process::ExitCode;
use std::time::Duration;

use pinshuo_healthcheck::{check, parse_socket, Mode, DEFAULT_TIMEOUT};

const USAGE: &str = "用法: pinshuo-healthcheck [--connect-only] [--timeout-ms 毫秒] <socket>\n  socket: /绝对路径 或 unix:/绝对路径\n  --connect-only  只检查能否连上(Gateway),不调 GetHealth";

fn main() -> ExitCode {
    let mut mode = Mode::Health;
    let mut timeout = DEFAULT_TIMEOUT;
    let mut socket = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--connect-only" => mode = Mode::ConnectOnly,
            "--timeout-ms" => match args.next().and_then(|v| v.parse::<u64>().ok()) {
                Some(ms) if ms > 0 => timeout = Duration::from_millis(ms),
                _ => return usage("--timeout-ms 后面要跟正整数"),
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other if other.starts_with("--") => return usage(&format!("不认识的选项 {other}")),
            other if socket.is_none() => socket = Some(other.to_string()),
            _ => return usage("只能给一个 socket"),
        }
    }
    let Some(socket) = socket else { return usage("缺少 socket") };
    let path = match parse_socket(&socket) {
        Ok(path) => path,
        Err(message) => return usage(&message),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("healthcheck: 起不了运行时: {err}");
            return ExitCode::from(1);
        }
    };
    let verdict = runtime.block_on(check(&path, mode, timeout));
    println!("{}", verdict.line);
    if verdict.healthy {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn usage(message: &str) -> ExitCode {
    eprintln!("healthcheck: {message}\n{USAGE}");
    ExitCode::from(2)
}
