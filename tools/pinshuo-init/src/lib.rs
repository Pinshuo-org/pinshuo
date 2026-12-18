//! Supervisor inside the container (decision 0051). Runs as PID 1: starts one "unit" (an engine binary, or a recognition service's entry script) and watches it,
//! answers `restart` and `status` on a control socket, so the Gateway can restart just the engine process without rebuilding the container.
//!
//! Usage: `pinshuo-init [--control <path>|auto] [--grace-ms N] [--signal INT|TERM] [--sweep] -- <command> [args…]`
//! `--sweep`: on a planned restart, after the unit stops, also clears other leftover processes in the container (Wine's wineserver leaves the process group and stays in the container,
//! and new processes attach to the old one). It only takes effect when this program is the container's PID 1, or its parent is PID 1 (`podman run --init`); otherwise it is ignored with a warning, so host processes are not killed by mistake.
//! `--control auto` derives `/…/<id>.ctl` from the `--listen unix:/…/<id>.sock` in the command.
//!
//! - **Unplanned exit is unchanged:** when the unit exits by itself, this program exits with the same exit code (killed by a signal → 128+signal),
//!   and the container exits with it, handled by `--restart on-failure` and the health check.
//! - **Stop:** on INT or TERM (`podman stop`; the orchestration uses SIGINT), the same signal is forwarded to the unit's leader process,
//!   and this program exits 0 after it exits. If it has not exited after the grace period, the whole process group is KILLed. Leftover processes in the group are also cleared once the unit exits.
//! - **Planned restart:** on `restart` from the control socket, first sends `--signal` to the leader process (default INT, matching the orchestration's `--stop-signal SIGINT`;
//!   backends rely on it to clean up their socket), KILLs it if it has not exited after `--grace-ms` (default 10000), then starts it again. The container does not exit.
//! - **Reaping zombies:** as PID 1, orphaned processes are re-parented to this program, and every loop reaps them with `waitpid(-1)`.
//!
//! Control socket: a Unix socket with mode 0600; one command per line; one question and answer per connection.
//! - `restart` → `ok restarted pid=<N> count=<K>` or `err <reason>`. Replies as soon as the new unit is started; does not wait for it to become ready.
//! - `status`  → `ok running pid=<N> restarts=<K> uptime_s=<S>`。
//! - anything else → `err unknown command`.
//!
//! It only starts, stops, forwards signals, reaps, and serves this socket. It records no user input; the log only has starts, exits and restarts.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

const USAGE: &str = "Usage: pinshuo-init [--control <path>|auto] [--grace-ms MS] [--signal INT|TERM] [--sweep] -- <command> [args…]";
const DEFAULT_GRACE: Duration = Duration::from_millis(10_000);
const TICK: Duration = Duration::from_millis(50);
/// Longest time to wait for a command on one control connection, so a silent connection cannot stall the supervision loop.
const CONTROL_READ_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub control: Option<PathBuf>,
    pub grace: Duration,
    /// Signal sent first on stop and restart.
    pub signal: i32,
    /// On a planned restart, clears all processes in the container except itself, PID 1 and its own parent (see [`sweep`]).
    pub sweep: bool,
    pub command: Vec<OsString>,
}

/// Parses the command line (excluding the program name).
pub fn parse_args(args: Vec<OsString>) -> Result<Options, String> {
    let mut control: Option<OsString> = None;
    let mut grace = DEFAULT_GRACE;
    let mut signal = libc::SIGINT;
    let mut sweep = false;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.to_str() {
            Some("--") => {
                let command: Vec<OsString> = iter.collect();
                if command.is_empty() {
                    return Err("missing command after --".into());
                }
                let control = match control {
                    Some(value) if value == "auto" => control_beside_socket(&command),
                    Some(value) => Some(PathBuf::from(value)),
                    None => None,
                };
                return Ok(Options {
                    control,
                    grace,
                    signal,
                    sweep,
                    command,
                });
            }
            Some("--control") => {
                control = Some(iter.next().ok_or("--control must be followed by a path or auto")?);
            }
            Some("--grace-ms") => {
                let ms = iter
                    .next()
                    .and_then(|v| v.into_string().ok())
                    .and_then(|v| v.parse::<u64>().ok())
                    .ok_or("--grace-ms must be followed by a number of milliseconds")?;
                grace = Duration::from_millis(ms);
            }
            Some("--sweep") => sweep = true,
            Some("--signal") => {
                signal = match iter.next().as_deref().and_then(|v| v.to_str()) {
                    Some("INT") => libc::SIGINT,
                    Some("TERM") => libc::SIGTERM,
                    _ => return Err("--signal must be INT or TERM".into()),
                };
            }
            Some("-h") | Some("--help") => return Err(String::new()),
            _ => return Err(format!("unknown argument {}", arg.to_string_lossy())),
        }
    }
    Err("missing -- and command".into())
}

/// `--control auto`: `<id>.ctl` is placed next to the engine's `--listen unix:/…/<id>.sock`.
/// The same image (for example the Wanxiang image also runs rime-ice and rime-frost) is told apart only by the `--listen` given by the orchestration, so the control socket name is derived from it.
/// If the command has no `--listen`, or the Unix address is not a `.sock`, no control socket is opened (the engine still runs, but does not take part in planned restarts).
fn control_beside_socket(command: &[OsString]) -> Option<PathBuf> {
    let mut iter = command.iter().skip(1);
    while let Some(arg) = iter.next() {
        let arg = arg.to_str()?;
        let value = if arg == "--listen" {
            iter.next()?.to_str()?
        } else if let Some(value) = arg.strip_prefix("--listen=") {
            value
        } else {
            continue;
        };
        let path = value.strip_prefix("unix:")?;
        let stem = path.strip_suffix(".sock")?;
        return Some(PathBuf::from(format!("{stem}.ctl")));
    }
    None
}

pub fn main_with_args(args: Vec<OsString>) -> ExitCode {
    let options = match parse_args(args) {
        Ok(options) => options,
        Err(message) => {
            if message.is_empty() {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            eprintln!("pinshuo-init: {message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    ExitCode::from(run(options))
}

static PENDING_SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_signal(signal: libc::c_int) {
    PENDING_SIGNAL.store(signal, Ordering::SeqCst);
}

fn install_handlers() {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: only sets a signal handler that writes an atomic variable; the sigaction struct is zeroed first, then filled in.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

/// Folds the waitpid status into an exit code: a normal exit uses its code; killed by a signal is 128+signal.
fn exit_code(status: libc::c_int) -> u8 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status) as u8
    } else if libc::WIFSIGNALED(status) {
        (128 + libc::WTERMSIG(status)).min(255) as u8
    } else {
        1
    }
}

struct Unit {
    pid: libc::pid_t,
    started: Instant,
}

struct Supervisor {
    options: Options,
    unit: Unit,
    restarts: u64,
}

impl Supervisor {
    fn spawn(options: &Options) -> std::io::Result<Unit> {
        let mut command = Command::new(&options.command[0]);
        command.args(&options.command[1..]);
        // The unit has its own process group: signals go to the whole group, so child processes started by the script stop too.
        command.process_group(0);
        let child = command.spawn()?;
        let pid = child.id() as libc::pid_t;
        // Does not wait on a Child: waitpid(-1) must also reap orphan processes, so this program collects all statuses.
        drop(child);
        Ok(Unit {
            pid,
            started: Instant::now(),
        })
    }

    /// Reaps all exited child processes; returns the unit's status if the unit has exited.
    fn reap(&mut self) -> Option<libc::c_int> {
        let mut unit_status = None;
        loop {
            let mut status: libc::c_int = 0;
            // SAFETY: status is a valid stack variable.
            let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if pid <= 0 {
                return unit_status;
            }
            if pid == self.unit.pid {
                unit_status = Some(status);
            }
        }
    }

    /// Sent only to the unit's leader process, which forwards the stop signal to its own children (the recognition service's entry script cleans up its two child processes this way),
    /// consistent with the earlier `podman run --init` behavior of sending only to PID 1.
    fn signal_leader(&self, signal: libc::c_int) {
        // SAFETY: sends a signal to one pid; if the process is already gone it returns ESRCH, which is ignored.
        unsafe {
            libc::kill(self.unit.pid, signal);
        }
    }

    fn kill_group(&self, signal: libc::c_int) {
        // SAFETY: sends a signal to a process group; returns ESRCH if the group does not exist, which is ignored.
        unsafe {
            libc::kill(-self.unit.pid, signal);
        }
    }

    /// Stops the unit: first sends `signal` to the leader process; if it has not exited within the grace period, KILLs the whole process group; after the unit exits, clears leftovers in the group again.
    /// Returns the unit's exit status (None if unavailable).
    fn stop_unit(&mut self, signal: libc::c_int) -> Option<libc::c_int> {
        self.signal_leader(signal);
        let deadline = Instant::now() + self.options.grace;
        let mut status = None;
        while status.is_none() {
            status = self.reap();
            if status.is_some() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if status.is_none() {
            self.kill_group(libc::SIGKILL);
            // A process just killed is reaped quickly; wait at most another 5 seconds to avoid a hang in extreme cases.
            let hard = Instant::now() + Duration::from_secs(5);
            while status.is_none() && Instant::now() < hard {
                status = self.reap();
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        // The unit has exited; the group may still contain processes it started.
        self.kill_group(libc::SIGKILL);
        status
    }

    fn restart(&mut self) -> Result<String, String> {
        eprintln!("pinshuo-init: planned restart, stopping pid={}", self.unit.pid);
        self.stop_unit(self.options.signal);
        if self.options.sweep {
            sweep(self);
        }
        match Self::spawn(&self.options) {
            Ok(unit) => {
                self.unit = unit;
                self.restarts += 1;
                eprintln!(
                    "pinshuo-init: restarted pid={} count={}",
                    self.unit.pid, self.restarts
                );
                Ok(format!(
                    "ok restarted pid={} count={}",
                    self.unit.pid, self.restarts
                ))
            }
            Err(err) => Err(format!("err spawn failed: {}", err.kind())),
        }
    }

    fn handle(&mut self, mut stream: UnixStream) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(CONTROL_READ_TIMEOUT));
        let mut line = String::new();
        if BufReader::new(&stream).take_line(&mut line).is_err() {
            return;
        }
        let reply = match line.trim() {
            "restart" => match self.restart() {
                Ok(reply) => reply,
                Err(reply) => {
                    // If the restart fails there is no unit to watch: exit, so the container is treated as failed and restarted by the orchestration.
                    let _ = writeln!(stream, "{reply}");
                    std::process::exit(127);
                }
            },
            "status" => format!(
                "ok running pid={} restarts={} uptime_s={}",
                self.unit.pid,
                self.restarts,
                self.unit.started.elapsed().as_secs()
            ),
            _ => "err unknown command".to_string(),
        };
        let _ = writeln!(stream, "{reply}");
    }
}

/// Is this program in charge of the container's PID namespace: is it PID 1, or is its parent PID 1 (`--init`'s catatonit)?
fn owns_namespace() -> bool {
    // SAFETY: getpid and getppid take no arguments and cannot fail.
    unsafe { libc::getpid() == 1 || libc::getppid() == 1 }
}

/// Clears leftover processes in the container: sends KILL to all processes except itself, PID 1 and its own parent, then reaps them. Only done when [`owns_namespace`] holds.
fn sweep(supervisor: &mut Supervisor) {
    if !owns_namespace() {
        eprintln!(
            "pinshuo-init: --sweep only takes effect in a container (this program is PID 1 or a child of PID 1); ignored here"
        );
        return;
    }
    // SAFETY: as above.
    let (me, parent) = unsafe { (libc::getpid(), libc::getppid()) };
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return;
    };
    let mut killed = 0;
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<libc::pid_t>().ok())
        else {
            continue;
        };
        if pid == me || pid == 1 || pid == parent {
            continue;
        }
        // SAFETY: sends a signal to one pid.
        if unsafe { libc::kill(pid, libc::SIGKILL) } == 0 {
            killed += 1;
        }
    }
    if killed > 0 {
        eprintln!("pinshuo-init: cleared {killed} leftover processes");
        std::thread::sleep(Duration::from_millis(100));
        supervisor.reap();
    }
}

/// Reads one line, at most 256 bytes, so the peer cannot keep sending data forever.
trait TakeLine {
    fn take_line(&mut self, line: &mut String) -> std::io::Result<usize>;
}

impl<R: BufRead> TakeLine for R {
    fn take_line(&mut self, line: &mut String) -> std::io::Result<usize> {
        use std::io::Read;
        let mut limited = self.by_ref().take(256);
        limited.read_line(line)
    }
}

fn bind_control(path: &PathBuf) -> std::io::Result<UnixListener> {
    let _ = std::fs::remove_file(path);
    // Tighten the umask before bind so the socket is 0600 as soon as it appears; the permissions are then set explicitly once more as a fallback.
    // SAFETY: umask only changes this process's file creation mask.
    let old = unsafe { libc::umask(0o177) };
    let bound = UnixListener::bind(path);
    unsafe {
        libc::umask(old);
    }
    let listener = bound?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// Runs until the unit exits or a stop signal arrives, then returns the process exit code.
pub fn run(options: Options) -> u8 {
    install_handlers();
    let listener = match options.control.as_ref().map(bind_control) {
        Some(Ok(listener)) => Some(listener),
        Some(Err(err)) => {
            eprintln!("pinshuo-init: cannot create the control socket: {err}");
            return 1;
        }
        None => None,
    };
    let unit = match Supervisor::spawn(&options) {
        Ok(unit) => unit,
        Err(err) => {
            eprintln!(
                "pinshuo-init: cannot start {}: {err}",
                options.command[0].to_string_lossy()
            );
            return 127;
        }
    };
    let mut supervisor = Supervisor {
        options,
        unit,
        restarts: 0,
    };
    let code = supervise(&mut supervisor, listener.as_ref());
    if let Some(path) = supervisor.options.control.as_ref() {
        let _ = std::fs::remove_file(path);
    }
    code
}

fn supervise(supervisor: &mut Supervisor, listener: Option<&UnixListener>) -> u8 {
    loop {
        let signal = PENDING_SIGNAL.swap(0, Ordering::SeqCst);
        if signal != 0 {
            // Stop: forward the same signal received to the unit; a normal stop exits with code 0.
            supervisor.stop_unit(signal);
            return 0;
        }
        if let Some(status) = supervisor.reap() {
            supervisor.kill_group(libc::SIGKILL);
            let code = exit_code(status);
            eprintln!("pinshuo-init: unit exited with code {code}");
            return code;
        }
        if let Some(listener) = listener {
            match listener.accept() {
                Ok((stream, _)) => supervisor.handle(stream),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => eprintln!("pinshuo-init: failed to accept control connection: {err}"),
            }
        }
        std::thread::sleep(TICK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_options_and_command() {
        let options = parse_args(args(&[
            "--control",
            "/run/x.ctl",
            "--grace-ms",
            "300",
            "--signal",
            "TERM",
            "--",
            "/bin/a",
            "-b",
        ]))
        .unwrap();
        assert_eq!(options.control, Some(PathBuf::from("/run/x.ctl")));
        assert_eq!(options.grace, Duration::from_millis(300));
        assert_eq!(options.signal, libc::SIGTERM);
        assert_eq!(options.command, args(&["/bin/a", "-b"]));
    }

    #[test]
    fn control_auto_follows_the_listen_socket() {
        let options = parse_args(args(&[
            "--control",
            "auto",
            "--",
            "/bin/engine",
            "--listen",
            "unix:/run/pinshuo/rime-ice.sock",
            "--engine-id",
            "rime-ice",
        ]))
        .unwrap();
        assert_eq!(
            options.control,
            Some(PathBuf::from("/run/pinshuo/rime-ice.ctl"))
        );
        let options = parse_args(args(&[
            "--control",
            "auto",
            "--",
            "e",
            "--listen=unix:/run/pinshuo/a.sock",
        ]))
        .unwrap();
        assert_eq!(options.control, Some(PathBuf::from("/run/pinshuo/a.ctl")));
    }

    #[test]
    fn control_auto_without_a_unix_socket_means_no_control() {
        for command in [
            &["--control", "auto", "--", "e"][..],
            &[
                "--control",
                "auto",
                "--",
                "e",
                "--listen",
                "127.0.0.1:50051",
            ][..],
            &[
                "--control",
                "auto",
                "--",
                "e",
                "--listen",
                "unix:/run/x/other",
            ][..],
        ] {
            assert_eq!(
                parse_args(args(command)).unwrap().control,
                None,
                "{command:?}"
            );
        }
    }

    #[test]
    fn sweep_flag_is_parsed() {
        assert!(parse_args(args(&["--sweep", "--", "x"])).unwrap().sweep);
        assert!(!parse_args(args(&["--", "x"])).unwrap().sweep);
    }

    #[test]
    fn defaults() {
        let options = parse_args(args(&["--", "x"])).unwrap();
        assert_eq!(options.control, None);
        assert_eq!(options.grace, DEFAULT_GRACE);
        assert_eq!(options.signal, libc::SIGINT);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse_args(args(&[])).is_err());
        assert!(parse_args(args(&["--"])).is_err());
        assert!(parse_args(args(&["--signal", "HUP", "--", "x"])).is_err());
        assert!(parse_args(args(&["--grace-ms", "abc", "--", "x"])).is_err());
        assert!(parse_args(args(&["--nope", "--", "x"])).is_err());
        assert!(parse_args(args(&["x"])).is_err());
    }

    #[test]
    fn exit_codes() {
        assert_eq!(exit_code(3 << 8), 3);
        assert_eq!(exit_code(libc::SIGKILL), 128 + 9);
    }
}
