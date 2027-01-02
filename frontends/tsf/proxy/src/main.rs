//! pinshuo-proxy: the Rust version of the Windows frontend's proxy process (decision 0015).
//!
//! The TSF DLL is loaded into every application and cannot carry gRPC; it only hands keypresses to this process through a named pipe,
//! and here the same pinyin state machine connects to the Gateway. One proxy per user (single instance).
//!
//! Gateway address: environment variable PINSHUO_GATEWAY_ADDR; if absent, read the first line of the config file %APPDATA%\pinshuo\gateway-addr.
//! If neither is present, exit with an explicit error and do not fall back to the default address (decision 0002's blocking condition).
//!
//! Arguments: `--pipe <name>` or the environment variable PINSHUO_TSF_PIPE specifies the pipe name (for tests; does not take the single-instance mutex).

use std::process::ExitCode;
use std::time::Duration;

use pinshuo_tsf_proxy::addr::resolve_gateway_address;
use pinshuo_tsf_proxy::gateway::TonicGateway;

const CALL_TIMEOUT: Duration = Duration::from_millis(700);
const CAPABILITY_TIMEOUT: Duration = Duration::from_millis(2000);

fn env_get(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn main() -> ExitCode {
    // Pipe name: empty = the current user's default pipe.
    let mut pipe_name = env_get("PINSHUO_TSF_PIPE").unwrap_or_default();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--pipe" {
            if let Some(v) = args.next() {
                pipe_name = v;
            }
        }
    }

    // Single instance: only one proxy per logon session. When a test pipe name is used, skip this (it uses its own pipe name).
    #[cfg(windows)]
    let _instance = if pipe_name.is_empty() {
        match pinshuo_tsf_proxy::winpipe::SingleInstance::acquire() {
            Some(guard) => Some(guard),
            None => return ExitCode::SUCCESS, // A proxy is already running
        }
    } else {
        None
    };

    let address = match resolve_gateway_address(&env_get) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("pinshuo-proxy: not started: {e}");
            return ExitCode::from(1);
        }
    };
    let gateway = match TonicGateway::connect(&address.target, CALL_TIMEOUT) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("pinshuo-proxy: not started: {e}");
            return ExitCode::from(1);
        }
    };
    if let Err(e) = gateway.probe_capabilities(CAPABILITY_TIMEOUT) {
        // Unknown capabilities are not a startup failure: input proceeds as usual, and the Gateway is consulted on keypress.
        eprintln!("pinshuo-proxy: gateway capabilities unknown: {e}");
    }
    run(gateway, pipe_name, address.target)
}

#[cfg(windows)]
fn run(gateway: TonicGateway, pipe_name: String, gateway_target: String) -> ExitCode {
    use pinshuo_frontend_core::address::GatewayAddress;
    use pinshuo_frontend_core::status_watcher::{StatusWatcher, DEFAULT_POLL_INTERVAL, DEFAULT_RETRY_DELAY};
    use pinshuo_frontend_core::ui_client::UiClient;
    use pinshuo_tsf_proxy::controller::default_symbol_source;
    use pinshuo_tsf_proxy::server::Server;
    use pinshuo_tsf_proxy::winpipe::{install_ctrl_handler, PipeListener};
    use pinshuo_tsf_proxy::audio::SystemMicrophone;
    use pinshuo_tsf_proxy::voice::VoiceSetup;

    let listener = match PipeListener::create(&pipe_name) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("pinshuo-proxy: {e}");
            return ExitCode::from(1);
        }
    };
    // UI helper process (pinshuo-ui): candidate card, floating toolbar, tray. If PINSHUO_UI=off or it is not found, this is None, and everything falls back to the system candidate window.
    let ui = UiClient::shared("tsf");
    pinshuo_tsf_proxy::log::info(if ui.is_some() { "ui helper client: enabled" } else { "ui helper client: disabled (PINSHUO_UI=off or no user name)" });
    // Start connecting (launching it if needed) to the helper process as soon as the proxy starts: Qt cold start takes several seconds, so waiting for the first keypress would make the first composition use only the system candidate window.
    if let Some(ui) = &ui {
        ui.warm_up();
    }
    // The service status needed by the tray: continuously reads the Gateway's WatchStatus and hands it to the helper process. Lives as long as the process; not started when PINSHUO_UI_TRAY=off.
    let _watcher = ui.as_ref().filter(|_| !matches!(std::env::var("PINSHUO_UI_TRAY").ok().as_deref(), Some("off" | "0" | "false" | "no"))).and_then(|ui| {
        let ui = ui.clone();
        StatusWatcher::new(&GatewayAddress { target: gateway_target.clone() }, move |overview| ui.set_service_overview(&overview), DEFAULT_RETRY_DELAY, DEFAULT_POLL_INTERVAL).ok()
    });
    let voice = VoiceSetup { address: GatewayAddress { target: gateway_target.clone() }, microphone: std::sync::Arc::new(SystemMicrophone) };
    let mut server = Server::start_with_voice(listener, std::sync::Arc::new(gateway), default_symbol_source(), ui, Some(voice));
    install_ctrl_handler(server.quit_handle());
    eprintln!("pinshuo-proxy: listening");
    server.wait();
    server.stop();
    ExitCode::SUCCESS
}

#[cfg(not(windows))]
fn run(_gateway: TonicGateway, _pipe_name: String, _gateway_target: String) -> ExitCode {
    eprintln!("pinshuo-proxy: the named-pipe server only exists on Windows; the logic is tested through the library on this platform");
    ExitCode::from(2)
}
