//! IBus engine end-to-end test: a real `ibus-daemon` (started temporarily in the container) + the real build of `ibus-engine-pinshuo` + a fake Gateway (real gRPC, scripted replies)
//! + a fake UI helper process. This process plays the application: it creates the input context, sets the global engine, sends keys, and records the commit, preedit and candidate table signals the engine sends back,
//! and asserts them against the requests the Gateway and the helper received.
//!
//! Usage: `ibus-harness <scenario> <fake Gateway socket path>`. The engine process is started by the daemon from the component file,
//! and inherits the daemon's environment, so `run-in-container.sh` sets `PINSHUO_GATEWAY_ADDR` before starting the daemon.
//! The fake Gateway and fake helper process are test fixtures of the core crate (`frontends/core/tests/common`), included as they are rather than duplicated.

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

/// Prints the result of one assertion. A failure only increments the count; the scenario keeps running (as in the old C++ harness).
pub fn check(ok: bool, what: &str) {
    println!("{} {what}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        FAILURES.fetch_add(1, Ordering::SeqCst);
    }
}

/// What a scenario uses.
pub struct Ctx {
    pub app: client::App,
    pub gw: FakeGateway,
    /// Fake UI helper process; only started for scenarios that need the helper.
    pub helper: Option<FakeHelper>,
}

impl Ctx {
    pub fn helper(&self) -> &FakeHelper {
        self.helper.as_ref().expect("this scenario starts a fake helper")
    }
}

/// If a scenario hangs, kill the process and report failure, so one bad scenario does not stall the whole test run.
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
            // Declare that these two capabilities are absent before the engine connects.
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
