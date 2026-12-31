//! The server: process-wide state, start-up, and the command-line modes.

mod controller;
mod escape;
mod microphone;
mod mode_badge;
mod register;
mod surface;

use std::cell::OnceCell;
use std::panic::AssertUnwindSafe;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AllocAnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSBundle, NSDictionary, NSNumber, NSString};
use objc2_input_method_kit::{
    kIMKSingleColumnScrollingCandidatePanel, IMKCandidates, IMKCandidatesSendServerKeyEventFirst,
    IMKServer,
};
use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::connection::Connection;
use pinshuo_frontend_core::status_watcher::{StatusWatcher, DEFAULT_POLL_INTERVAL, DEFAULT_RETRY_DELAY};
use pinshuo_frontend_core::ui_client::UiClient;
use pinshuo_macos_logic::address::{self, AddressSource};
use pinshuo_macos_logic::engine::{LogFn, LogLevel, CALL_TIMEOUT, CAPABILITY_TIMEOUT};
use pinshuo_macos_logic::main_thread::{Dispatcher, MainThread};

use crate::logger::FileLog;

/// Name the Gateway sees in `OpenSession` (`frontend_id`), and in its logs.
pub const FRONTEND_ID: &str = "macos";
/// Class IMK instantiates per client; must equal `InputMethodServerControllerClass` in `Info.plist`.
pub const CONTROLLER_CLASS: &str = "PinshuoInputController";
/// Used when `Info.plist` has no `InputMethodConnectionName` (it always should).
const FALLBACK_CONNECTION: &str = "Pinshuo_1_Connection";

/// State shared by every controller. Lives on the main thread for the life of the process.
pub struct App {
    pub client: Rc<Client>,
    pub candidates: Retained<IMKCandidates>,
    pub main: MainThread,
    pub log: LogFn,
    _server: Retained<IMKServer>,
}

thread_local! {
    static APP: OnceCell<Rc<App>> = const { OnceCell::new() };
}

/// The process state, or `None` before start-up finished (IMK only creates controllers after `run` starts, so controllers always find it).
pub fn app() -> Option<Rc<App>> {
    APP.with(|cell| cell.get().cloned())
}

static LOG: OnceLock<FileLog> = OnceLock::new();

fn log_file() -> &'static FileLog {
    LOG.get_or_init(|| FileLog::new(FileLog::default_path()))
}

pub fn log(level: LogLevel, message: &str) {
    log_file().write(
        if level == LogLevel::Warn {
            "warn"
        } else {
            "info"
        },
        message,
    );
}

/// Runs an Objective-C entry point's body; a panic is logged and turned into `fallback` instead of unwinding into IMK (which would abort the process).
pub fn guard<T>(what: &str, fallback: T, f: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(AssertUnwindSafe(f)) {
        Ok(value) => value,
        Err(_) => {
            log(
                LogLevel::Warn,
                &format!("{what}: panicked; the key goes back to the application"),
            );
            fallback
        }
    }
}

/// The main dispatch queue, drained by the application's run loop.
struct MainQueue;

impl Dispatcher for MainQueue {
    fn post(&self, task: Box<dyn FnOnce() + Send>) {
        DispatchQueue::main().exec_async(task);
    }

    fn post_after(&self, delay: Duration, task: Box<dyn FnOnce() + Send>) {
        let when = DispatchTime::try_from(delay).unwrap_or(DispatchTime::NOW);
        if DispatchQueue::main().after(when, task).is_err() {
            log(LogLevel::Warn, "dispatch_after: rejected");
        }
    }
}

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => run(),
        Some("--register") => register::register(args.get(1).map(String::as_str)),
        Some("--disable") => register::disable(),
        Some("--version") => {
            println!("pinshuo-macos {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(_) => {
            eprintln!("usage: pinshuo-macos [--register [Pinshuo.app] | --disable | --version]");
            ExitCode::from(2)
        }
    }
}

fn info_string(bundle: &NSBundle, key: &str) -> Option<String> {
    let value = bundle.objectForInfoDictionaryKey(&NSString::from_str(key))?;
    value.downcast::<NSString>().ok().map(|s| s.to_string())
}

fn run() -> ExitCode {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("pinshuo-macos: must start on the main thread");
        return ExitCode::from(1);
    };
    std::panic::set_hook(Box::new(|info| {
        let place = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        log(LogLevel::Warn, &format!("panic at {place}"));
    }));
    let log_fn: LogFn = Arc::new(log);

    // The Gateway runs in a container and is reached over loopback TCP (decision 0074 item 5).
    let (gateway, source) = match address::resolve() {
        Ok(found) => found,
        Err(error) => {
            log(LogLevel::Warn, &format!("not started: {error}"));
            return ExitCode::from(1);
        }
    };
    let source = match source {
        AddressSource::Environment => "environment",
        AddressSource::File => "gateway-addr file",
        AddressSource::Default => "default",
    };
    log(
        LogLevel::Info,
        &format!(
            "starting {} with the Gateway at {} ({source})",
            env!("CARGO_PKG_VERSION"),
            gateway.target
        ),
    );
    let connection = match Connection::new(&gateway) {
        Ok(connection) => connection,
        Err(error) => {
            log(LogLevel::Warn, &format!("not started: {error}"));
            return ExitCode::from(1);
        }
    };
    let client = Rc::new(Client::new(connection, CALL_TIMEOUT, FRONTEND_ID));
    if let Err(error) = client.connection().get_capabilities(CAPABILITY_TIMEOUT) {
        // Not a start-up failure: the containers may still be starting; every key asks again.
        log(
            LogLevel::Warn,
            &format!("gateway capabilities unknown: {error}"),
        );
    }

    let bundle = NSBundle::mainBundle();
    let connection_name = info_string(&bundle, "InputMethodConnectionName")
        .unwrap_or_else(|| FALLBACK_CONNECTION.to_string());
    let Some(bundle_id) = bundle.bundleIdentifier() else {
        log(
            LogLevel::Warn,
            "not started: no bundle identifier (run Pinshuo.app, not the bare binary)",
        );
        return ExitCode::from(1);
    };
    // Service status for the settings panel's engine lists; watched for as long as the process runs. The first status also starts the helper.
    let _status_watcher = UiClient::shared(FRONTEND_ID).and_then(|ui| {
        StatusWatcher::new(
            &gateway,
            move |overview| ui.set_service_overview(&overview),
            DEFAULT_RETRY_DELAY,
            DEFAULT_POLL_INTERVAL,
        )
        .map_err(|error| log(LogLevel::Warn, &format!("status watch: {error}")))
        .ok()
    });
    // IMKServer looks the class up by the name in Info.plist when it is created. Registering it any later leaves the server with no controller
    // class: applications still activate the input method, but every key passes through as a Latin letter.
    controller::register_class();
    // SAFETY: plain initialisers with valid, non-nil arguments, on the main thread.
    let server = unsafe {
        IMKServer::initWithName_bundleIdentifier(
            IMKServer::alloc(),
            Some(&NSString::from_str(&connection_name)),
            Some(&bundle_id),
        )
    };
    let Some(server) = server else {
        log(
            LogLevel::Warn,
            &format!("not started: IMKServer refused connection {connection_name}"),
        );
        return ExitCode::from(1);
    };
    let candidates = unsafe {
        IMKCandidates::initWithServer_panelType(
            IMKCandidates::alloc(mtm),
            Some(&server),
            kIMKSingleColumnScrollingCandidatePanel as usize,
        )
    };
    let Some(candidates) = candidates else {
        log(
            LogLevel::Warn,
            "not started: IMKCandidates could not be created",
        );
        return ExitCode::from(1);
    };
    // SAFETY: documented attribute keys and values; the panel lives as long as the process.
    unsafe {
        // Keys reach the controller first, so paging and selection stay with the Gateway; the panel only shows the page.
        let yes = NSNumber::new_bool(true);
        let attributes = NSDictionary::<NSString, AnyObject>::from_slices(
            &[IMKCandidatesSendServerKeyEventFirst],
            &[&*yes as &AnyObject],
        );
        let attributes: Retained<NSDictionary> = Retained::cast_unchecked(attributes);
        candidates.setAttributes(Some(&attributes));
        candidates.setDismissesAutomatically(false);
    }

    let app = Rc::new(App {
        client,
        candidates,
        main: MainThread::new(Arc::new(MainQueue)),
        log: log_fn,
        _server: server,
    });
    APP.with(|cell| {
        let _ = cell.set(app);
    });
    log(LogLevel::Info, &format!("serving {connection_name}"));
    NSApplication::sharedApplication(mtm).run();
    ExitCode::SUCCESS
}
