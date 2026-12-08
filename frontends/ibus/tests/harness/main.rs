//! IBus 引擎端到端测试:真实的 `ibus-daemon`(容器里临时起)+ 真实构建的 `ibus-engine-pinshuo` + 假 Gateway(真 gRPC,脚本应答)
//! + 假界面辅助进程。本进程扮演应用:创建输入上下文、设全局引擎、发按键,记录引擎发回的上屏、预编辑和候选表信号,
//! 断言它们和 Gateway、辅助进程收到的请求。
//!
//! 用法:`ibus-harness <场景> <假 Gateway 的 socket 路径>`。引擎进程由守护进程按组件文件启动,
//! 它继承守护进程的环境,所以 `run-in-container.sh` 在启动守护进程前就设好 `PINSHUO_GATEWAY_ADDR`。
//! 假 Gateway 和假辅助进程是核心 crate 的测试装置(`frontends/core/tests/common`),原样引入,不另写一份。

#[path = "../../../core/tests/common/fake_gateway.rs"]
mod fake_gateway;
#[path = "../../../core/tests/common/fake_helper.rs"]
mod fake_helper;

mod client;
mod scenarios;
mod script;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use fake_gateway::FakeGateway;
use fake_helper::FakeHelper;

const SCENARIO_SECONDS: u64 = 60;

static FAILURES: AtomicUsize = AtomicUsize::new(0);

/// 打印一项断言的结果。失败只记数,场景继续往下跑(与旧 C++ harness 一致)。
pub fn check(ok: bool, what: &str) {
    println!("{} {what}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        FAILURES.fetch_add(1, Ordering::SeqCst);
    }
}

/// 一个场景用到的东西。
pub struct Ctx {
    pub app: client::App,
    pub gw: FakeGateway,
    /// 假界面辅助进程;只有要求辅助进程的场景才起。
    pub helper: Option<FakeHelper>,
}

impl Ctx {
    pub fn helper(&self) -> &FakeHelper {
        self.helper.as_ref().expect("this scenario starts a fake helper")
    }
}

/// 场景卡住时把进程杀掉并报失败,不让一个坏场景拖住整套测试。
fn arm_watchdog(seconds: u64) -> Arc<AtomicBool> {
    let disarmed = Arc::new(AtomicBool::new(false));
    let flag = disarmed.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(seconds));
        if !flag.load(Ordering::SeqCst) {
            println!("FAIL scenario watchdog: still running after {seconds} s");
            std::process::exit(3);
        }
    });
    disarmed
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: ibus-harness <scenario> <gateway-socket>");
        return ExitCode::from(2);
    }
    let Some(scenario) = scenarios::ALL.iter().find(|s| s.name == args[1]) else {
        eprintln!("unknown scenario: {}", args[1]);
        return ExitCode::from(2);
    };
    let gw = match FakeGateway::start_unix(std::path::Path::new(&args[2])) {
        Ok(gw) => gw,
        Err(e) => {
            println!("FAIL fake Gateway did not start: {e}");
            return ExitCode::from(1);
        }
    };
    let mut helper = None;
    if scenario.helper {
        let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") else {
            println!("FAIL XDG_RUNTIME_DIR is not set");
            return ExitCode::from(1);
        };
        let socket = PathBuf::from(runtime).join("pinshuo-ui.sock");
        let Some(h) = FakeHelper::start(&socket) else {
            println!("FAIL fake helper did not start");
            return ExitCode::from(1);
        };
        if scenario.name == "toolbar-unsupported" {
            // 在引擎连上来之前就声明没有这两项能力。
            h.toolbar.store(false, Ordering::SeqCst);
            h.settings_panel.store(false, Ordering::SeqCst);
        }
        helper = Some(h);
    }
    let app = match client::App::connect() {
        Ok(app) => app,
        Err(e) => {
            println!("FAIL {e}");
            return ExitCode::from(1);
        }
    };
    let ctx = Ctx { app, gw, helper };

    let disarm = arm_watchdog(SCENARIO_SECONDS);
    (scenario.run)(&ctx);
    disarm.store(true, Ordering::SeqCst);

    let failures = FAILURES.load(Ordering::SeqCst);
    if failures == 0 {
        println!("scenario {}: passed", scenario.name);
        ExitCode::SUCCESS
    } else {
        println!("scenario {}: {failures} failure(s)", scenario.name);
        ExitCode::from(1)
    }
}
