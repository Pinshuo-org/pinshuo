//! 容器里的监督程序(决策 0051)。做 PID 1:拉起一个"单元"(引擎二进制,或识别服务的入口脚本),看管它,
//! 并在控制 socket 上响应 `restart` 和 `status`,让 Gateway 能只重启引擎进程、不重建容器。
//!
//! 用法:`pinshuo-init [--control <路径>|auto] [--grace-ms N] [--signal INT|TERM] [--sweep] -- <命令> [参数…]`
//! `--sweep`:计划重启时,单元停下后把容器里残留的其他进程也清掉(Wine 的 wineserver 会脱离进程组、留在容器里,
//! 新进程会接上旧的)。只在本程序是容器的 PID 1,或父进程是 PID 1(`podman run --init`)时生效,否则忽略并警告,免得误杀宿主机进程。
//! `--control auto` 从命令里的 `--listen unix:/…/<id>.sock` 推出 `/…/<id>.ctl`。
//!
//! - **非计划退出照旧:** 单元自己退出,本程序带着同样的退出码退出(被信号杀死按 128+信号),
//!   容器随之退出,由 `--restart on-failure` 和健康检查处理。
//! - **停止:** 收到 INT 或 TERM(`podman stop`,编排用的是 SIGINT)就把同一个信号转给单元的领头进程,
//!   等它退出后以 0 退出。超过宽限时间还没退就 KILL 整个进程组。单元退出后组里的残留进程也一并清掉。
//! - **计划重启:** 控制 socket 收到 `restart`,先给领头进程发 `--signal`(缺省 INT,与编排的 `--stop-signal SIGINT` 一致,
//!   后端靠它清理 socket),`--grace-ms`(缺省 10000)后还没退就 KILL,再重新拉起。容器不退出。
//! - **回收僵尸进程:** 作为 PID 1,孤儿进程都会挂到本程序下,每个循环都 `waitpid(-1)` 回收。
//!
//! 控制 socket:Unix socket,权限 0600,一行一条指令,一次连接一问一答。
//! - `restart` → `ok restarted pid=<N> count=<K>` 或 `err <原因>`。新单元拉起后就回复,不等它就绪。
//! - `status`  → `ok running pid=<N> restarts=<K> uptime_s=<S>`。
//! - 其他 → `err unknown command`。
//!
//! 只做拉起、停止、转发、回收和这个 socket。不记用户输入,日志只有拉起、退出和重启。

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

const USAGE: &str = "用法: pinshuo-init [--control <路径>|auto] [--grace-ms 毫秒] [--signal INT|TERM] [--sweep] -- <命令> [参数…]";
const DEFAULT_GRACE: Duration = Duration::from_millis(10_000);
const TICK: Duration = Duration::from_millis(50);
/// 一次控制连接里等指令的最长时间,免得一个不说话的连接卡住看管循环。
const CONTROL_READ_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub control: Option<PathBuf>,
    pub grace: Duration,
    /// 停止和重启时先发的信号。
    pub signal: i32,
    /// 计划重启时,把容器里除了自己、PID 1 和自己的父进程以外的进程都清掉(见 [`sweep`])。
    pub sweep: bool,
    pub command: Vec<OsString>,
}

/// 解析命令行(不含程序名)。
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
                    return Err("-- 后面缺少命令".into());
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
                control = Some(iter.next().ok_or("--control 后面要跟路径或 auto")?);
            }
            Some("--grace-ms") => {
                let ms = iter
                    .next()
                    .and_then(|v| v.into_string().ok())
                    .and_then(|v| v.parse::<u64>().ok())
                    .ok_or("--grace-ms 后面要跟毫秒数")?;
                grace = Duration::from_millis(ms);
            }
            Some("--sweep") => sweep = true,
            Some("--signal") => {
                signal = match iter.next().as_deref().and_then(|v| v.to_str()) {
                    Some("INT") => libc::SIGINT,
                    Some("TERM") => libc::SIGTERM,
                    _ => return Err("--signal 只能是 INT 或 TERM".into()),
                };
            }
            Some("-h") | Some("--help") => return Err(String::new()),
            _ => return Err(format!("不认识的参数 {}", arg.to_string_lossy())),
        }
    }
    Err("缺少 -- 和命令".into())
}

/// `--control auto`:引擎的 `--listen unix:/…/<id>.sock` 旁边放 `<id>.ctl`。
/// 同一个镜像(例如万象镜像也跑 rime-ice、rime-frost)只靠编排给的 `--listen` 区分身份,所以控制 socket 的名字从它推出来。
/// 命令里没有 `--listen` 或不是 `.sock` 的 Unix 地址,就不开控制 socket(引擎照常运行,只是不参与计划重启)。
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
        // SAFETY: 只设置一个只写原子变量的信号处理函数,sigaction 结构先清零再填。
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as usize;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

/// 把 waitpid 的状态折成退出码:正常退出用它的码,被信号杀死是 128+信号。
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
        // 单元自己一个进程组:信号发给整个组,脚本起的子进程也一起停。
        command.process_group(0);
        let child = command.spawn()?;
        let pid = child.id() as libc::pid_t;
        // 不用 Child 等它:waitpid(-1) 要同时回收孤儿进程,状态由本程序统一收。
        drop(child);
        Ok(Unit {
            pid,
            started: Instant::now(),
        })
    }

    /// 回收所有已退出的子进程;单元退出了就返回它的状态。
    fn reap(&mut self) -> Option<libc::c_int> {
        let mut unit_status = None;
        loop {
            let mut status: libc::c_int = 0;
            // SAFETY: status 是有效的栈变量。
            let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if pid <= 0 {
                return unit_status;
            }
            if pid == self.unit.pid {
                unit_status = Some(status);
            }
        }
    }

    /// 只发给单元的领头进程:停止信号由它转给自己的子进程(识别服务的入口脚本就是这样收拾两个子进程的),
    /// 和以前 `podman run --init` 只转给 PID 1 的行为一致。
    fn signal_leader(&self, signal: libc::c_int) {
        // SAFETY: 向一个 pid 发信号;进程已经没了返回 ESRCH,忽略。
        unsafe {
            libc::kill(self.unit.pid, signal);
        }
    }

    fn kill_group(&self, signal: libc::c_int) {
        // SAFETY: 向进程组发信号;进程组不存在时返回 ESRCH,忽略。
        unsafe {
            libc::kill(-self.unit.pid, signal);
        }
    }

    /// 停掉单元:先给领头进程发 `signal`,宽限时间内没退就 KILL 整个进程组;单元退出后再清一遍组里的残留。
    /// 返回单元的退出状态(拿不到时是 None)。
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
            // 刚杀死的进程很快就能回收;最多再等 5 秒,避免极端情况卡死。
            let hard = Instant::now() + Duration::from_secs(5);
            while status.is_none() && Instant::now() < hard {
                status = self.reap();
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        // 单元退了,组里可能还有它起的残留进程。
        self.kill_group(libc::SIGKILL);
        status
    }

    fn restart(&mut self) -> Result<String, String> {
        eprintln!("pinshuo-init: 计划重启,停止 pid={}", self.unit.pid);
        self.stop_unit(self.options.signal);
        if self.options.sweep {
            sweep(self);
        }
        match Self::spawn(&self.options) {
            Ok(unit) => {
                self.unit = unit;
                self.restarts += 1;
                eprintln!(
                    "pinshuo-init: 已重新拉起 pid={} count={}",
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
                    // 重启失败时没有单元可看管:退出,让容器按失败处理并被编排拉起。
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

/// 本程序在容器的 PID namespace 里"当家"吗:自己是 PID 1,或者父进程是 PID 1(`--init` 的 catatonit)。
fn owns_namespace() -> bool {
    // SAFETY: getpid、getppid 没有参数,不会失败。
    unsafe { libc::getpid() == 1 || libc::getppid() == 1 }
}

/// 清掉容器里残留的进程:除了自己、PID 1、自己的父进程,所有进程发 KILL,再回收。只在 [`owns_namespace`] 时做。
fn sweep(supervisor: &mut Supervisor) {
    if !owns_namespace() {
        eprintln!(
            "pinshuo-init: --sweep 只在容器里生效(本程序是 PID 1 或 PID 1 的子进程),这里忽略"
        );
        return;
    }
    // SAFETY: 同上。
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
        // SAFETY: 向一个 pid 发信号。
        if unsafe { libc::kill(pid, libc::SIGKILL) } == 0 {
            killed += 1;
        }
    }
    if killed > 0 {
        eprintln!("pinshuo-init: 清掉了 {killed} 个残留进程");
        std::thread::sleep(Duration::from_millis(100));
        supervisor.reap();
    }
}

/// 读一行,最多 256 字节,免得对端不断发数据。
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
    // 先收紧 umask 再 bind,socket 一出现就是 0600;之后再显式改一次权限兜底。
    // SAFETY: umask 只改本进程的文件创建掩码。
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

/// 运行到单元退出或收到停止信号,返回进程退出码。
pub fn run(options: Options) -> u8 {
    install_handlers();
    let listener = match options.control.as_ref().map(bind_control) {
        Some(Ok(listener)) => Some(listener),
        Some(Err(err)) => {
            eprintln!("pinshuo-init: 控制 socket 建不起来: {err}");
            return 1;
        }
        None => None,
    };
    let unit = match Supervisor::spawn(&options) {
        Ok(unit) => unit,
        Err(err) => {
            eprintln!(
                "pinshuo-init: 起不来 {}: {err}",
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
            // 停止:把收到的同一个信号转给单元,正常停止退出码 0。
            supervisor.stop_unit(signal);
            return 0;
        }
        if let Some(status) = supervisor.reap() {
            supervisor.kill_group(libc::SIGKILL);
            let code = exit_code(status);
            eprintln!("pinshuo-init: 单元退出,退出码 {code}");
            return code;
        }
        if let Some(listener) = listener {
            match listener.accept() {
                Ok((stream, _)) => supervisor.handle(stream),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => eprintln!("pinshuo-init: 接受控制连接失败: {err}"),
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
