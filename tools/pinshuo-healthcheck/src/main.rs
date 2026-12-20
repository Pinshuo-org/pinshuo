//! `pinshuo-healthcheck [--connect-only] [--timeout-ms N] <socket>`
//!
//! Exit codes: 0 healthy; 1 unhealthy; 2 invalid arguments. Usage is described in lib.rs and in the health check section of deploy/README.md.

use std::process::ExitCode;
use std::time::Duration;

use pinshuo_healthcheck::{check, parse_socket, Mode, DEFAULT_TIMEOUT};

const USAGE: &str = "Usage: pinshuo-healthcheck [--connect-only | --postprocess] [--timeout-ms MS] <socket>\n  socket: /absolute/path or unix:/absolute/path\n  --connect-only  only check whether the socket can be connected to (Gateway); do not call GetHealth\n  --postprocess   the socket speaks the completion protocol (translation container): call PostprocessService.GetHealth";

fn main() -> ExitCode {
    let mut mode = Mode::Health;
    let mut timeout = DEFAULT_TIMEOUT;
    let mut socket = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--connect-only" => mode = Mode::ConnectOnly,
            "--postprocess" => mode = Mode::Postprocess,
            "--timeout-ms" => match args.next().and_then(|v| v.parse::<u64>().ok()) {
                Some(ms) if ms > 0 => timeout = Duration::from_millis(ms),
                _ => return usage("--timeout-ms must be followed by a positive integer"),
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other if other.starts_with("--") => return usage(&format!("unknown option {other}")),
            other if socket.is_none() => socket = Some(other.to_string()),
            _ => return usage("only one socket may be given"),
        }
    }
    let Some(socket) = socket else { return usage("missing socket") };
    let path = match parse_socket(&socket) {
        Ok(path) => path,
        Err(message) => return usage(&message),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("healthcheck: cannot start the runtime: {err}");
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
