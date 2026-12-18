//! Behavior tests for the supervisor: it runs the real binary, with units that are small scripts run by `sh -c`.
//! A unit writes its own pid to a file; the tests use it to tell whether the process was replaced.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_pinshuo-init");

struct Init {
    child: Child,
    control: PathBuf,
    pidfile: PathBuf,
    _dir: tempfile::TempDir,
}

impl Init {
    /// `script` is the content for `sh -c`; it writes the pid to `$PIDFILE`.
    fn start(script: &str, extra: &[&str]) -> Init {
        let dir = tempfile::tempdir().unwrap();
        let control = dir.path().join("x.ctl");
        let pidfile = dir.path().join("pid");
        let child = Command::new(BIN)
            .args(["--control", control.to_str().unwrap()])
            .args(extra)
            .args(["--", "sh", "-c", script])
            .env("PIDFILE", &pidfile)
            .spawn()
            .unwrap();
        Init {
            child,
            control,
            pidfile,
            _dir: dir,
        }
    }

    fn unit_pid(&self) -> i32 {
        wait_for(|| {
            std::fs::read_to_string(&self.pidfile)
                .ok()
                .and_then(|t| t.trim().parse().ok())
        })
    }

    fn ask(&self, line: &str) -> String {
        wait_for(|| UnixStream::connect(&self.control).ok()); // socket ready
        let mut stream = UnixStream::connect(&self.control).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        writeln!(stream, "{line}").unwrap();
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).unwrap();
        reply.trim().to_string()
    }

    fn wait_exit(&mut self) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "supervisor did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn signal(&self, signal: i32) {
        unsafe { libc::kill(self.child.id() as i32, signal) };
    }
}

impl Drop for Init {
    fn drop(&mut self) {
        // First let the supervisor stop the unit normally, so the test leaves no orphan processes; force-kill only if that fails.
        if self.child.try_wait().ok().flatten().is_none() {
            self.signal(libc::SIGINT);
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_for<T>(mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for condition");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

fn gone(pid: i32) {
    wait_for(|| (!alive(pid) || is_zombie(pid)).then_some(()));
}

fn is_zombie(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map(|s| {
            s.rsplit(')')
                .next()
                .unwrap_or("")
                .trim_start()
                .starts_with('Z')
        })
        .unwrap_or(true)
}

/// Unit: writes the pid, then sleeps forever. `exec` makes the written pid the sleeping process itself.
const SLEEPER: &str = r#"echo $$ > "$PIDFILE"; exec sleep 1000"#;

#[test]
fn passes_through_the_unit_exit_code() {
    let mut init = Init::start("exit 3", &[]);
    assert_eq!(init.wait_exit().code(), Some(3));
}

#[test]
fn exit_zero_of_the_unit_is_exit_zero() {
    let mut init = Init::start("exit 0", &[]);
    assert_eq!(init.wait_exit().code(), Some(0));
}

#[test]
fn unit_killed_by_signal_gives_128_plus_signal() {
    let mut init = Init::start(r#"kill -9 $$"#, &[]);
    assert_eq!(init.wait_exit().code(), Some(128 + 9));
}

#[test]
fn missing_command_exits_127() {
    let status = Command::new(BIN)
        .args(["--", "/nonexistent/pinshuo-engine"])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(127));
}

#[test]
fn bad_arguments_exit_2() {
    let status = Command::new(BIN)
        .args(["--grace-ms", "x"])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}

#[test]
fn restart_replaces_the_unit_and_keeps_running() {
    let mut init = Init::start(SLEEPER, &[]);
    let first = init.unit_pid();
    assert!(init.ask("status").starts_with("ok running pid="));

    let reply = init.ask("restart");
    assert!(reply.starts_with("ok restarted pid="), "{reply}");
    assert!(reply.ends_with("count=1"), "{reply}");
    gone(first);
    let second = wait_for(|| Some(init.unit_pid()).filter(|pid| *pid != first));
    assert_ne!(first, second);
    assert!(alive(second));

    // The supervisor itself did not exit; the restart count in the status is 1.
    assert!(init.child.try_wait().unwrap().is_none());
    let status = init.ask("status");
    assert!(status.contains(&format!("pid={second}")), "{status}");
    assert!(status.contains("restarts=1"), "{status}");
}

#[test]
fn restart_kills_a_unit_that_ignores_the_signal_after_the_grace_period() {
    let stubborn = r#"trap '' INT TERM; echo $$ > "$PIDFILE"; while :; do sleep 0.1; done"#;
    let init = Init::start(stubborn, &["--grace-ms", "300"]);
    let first = init.unit_pid();
    let started = Instant::now();
    let reply = init.ask("restart");
    assert!(reply.starts_with("ok restarted"), "{reply}");
    assert!(started.elapsed() < Duration::from_secs(5), "KILL escalation too slow");
    gone(first);
}

#[test]
fn stop_signal_is_forwarded_and_exits_zero() {
    let mut init = Init::start(SLEEPER, &[]);
    let unit = init.unit_pid();
    init.signal(libc::SIGINT);
    assert_eq!(init.wait_exit().code(), Some(0));
    gone(unit);
}

#[test]
fn term_also_stops_cleanly() {
    let mut init = Init::start(SLEEPER, &[]);
    let unit = init.unit_pid();
    init.signal(libc::SIGTERM);
    assert_eq!(init.wait_exit().code(), Some(0));
    gone(unit);
}

#[test]
fn control_socket_is_private_and_removed_on_exit() {
    let mut init = Init::start(SLEEPER, &[]);
    init.unit_pid();
    wait_for(|| init.control.exists().then_some(()));
    let mode = std::fs::metadata(&init.control)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    init.signal(libc::SIGINT);
    init.wait_exit();
    assert!(!Path::new(&init.control).exists());
}

#[test]
fn unknown_command_is_rejected() {
    let init = Init::start(SLEEPER, &[]);
    init.unit_pid();
    assert_eq!(init.ask("reboot"), "err unknown command");
    assert_eq!(init.ask(""), "err unknown command");
}

#[test]
fn restart_also_stops_children_of_the_unit() {
    // The unit starts a background grandchild process; after a restart it must be gone too (same process group).
    let script = r#"sleep 1000 & echo $! > "$PIDFILE.child"; echo $$ > "$PIDFILE"; wait"#;
    let init = Init::start(script, &[]);
    init.unit_pid();
    let child_file = PathBuf::from(format!("{}.child", init.pidfile.display()));
    let grandchild: i32 = wait_for(|| {
        std::fs::read_to_string(&child_file)
            .ok()
            .and_then(|t| t.trim().parse().ok())
    });
    assert!(alive(grandchild));
    init.ask("restart");
    gone(grandchild);
}

#[test]
fn sweep_is_ignored_outside_a_container_and_kills_nothing_else() {
    // The test runs on the host: this program is neither PID 1 nor its parent, so --sweep must ignore it and neighboring processes must not be killed.
    let mut bystander = Command::new("sleep").arg("1000").spawn().unwrap();
    let init = Init::start(SLEEPER, &["--sweep"]);
    let first = init.unit_pid();
    let reply = init.ask("restart");
    assert!(reply.starts_with("ok restarted"), "{reply}");
    gone(first);
    assert!(bystander.try_wait().unwrap().is_none(), "bystander process was killed by mistake");
    let _ = bystander.kill();
    let _ = bystander.wait();
}
