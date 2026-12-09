//! pinshuo-proxy:Windows 前端的代理进程(决策 0015)的 Rust 版。
//!
//! TSF 的 DLL 会被加载进每个应用,不能带 gRPC;它只通过命名管道把按键交给这个进程,
//! 这里用同一套拼音状态机连 Gateway。每个用户一个代理(单实例)。
//!
//! Gateway 地址:环境变量 PINSHUO_GATEWAY_ADDR,没有就读配置文件 %APPDATA%\pinshuo\gateway-addr 的第一行。
//! 都没有时明确报错退出,不用默认地址凑合(决策 0002 的阻塞条件)。
//!
//! 参数:`--pipe <名字>` 或环境变量 PINSHUO_TSF_PIPE 指定管道名(测试用,不占单实例互斥量)。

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
    // 管道名:空 = 当前用户的默认管道。
    let mut pipe_name = env_get("PINSHUO_TSF_PIPE").unwrap_or_default();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--pipe" {
            if let Some(v) = args.next() {
                pipe_name = v;
            }
        }
    }

    // 单实例:同一登录会话里只有一个代理。测试用管道名时跳过(它用自己的管道名)。
    #[cfg(windows)]
    let _instance = if pipe_name.is_empty() {
        match pinshuo_tsf_proxy::winpipe::SingleInstance::acquire() {
            Some(guard) => Some(guard),
            None => return ExitCode::SUCCESS, // 已有一个代理在跑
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
        // 能力未知不是启动失败:输入照常进行,按键时再经 Gateway 判断。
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

    let listener = match PipeListener::create(&pipe_name) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("pinshuo-proxy: {e}");
            return ExitCode::from(1);
        }
    };
    // 界面辅助进程(pinshuo-ui):候选卡片、悬浮工具栏、托盘。PINSHUO_UI=off 或找不到时是 None,一切回到系统自带的候选窗。
    let ui = UiClient::shared("tsf");
    pinshuo_tsf_proxy::log::info(if ui.is_some() { "ui helper client: enabled" } else { "ui helper client: disabled (PINSHUO_UI=off or no user name)" });
    // 代理一起来就开始连(必要时拉起)辅助进程:Qt 冷启动要几秒,等到第一个按键才拉起,第一次组合就只能用系统候选窗。
    if let Some(ui) = &ui {
        ui.warm_up();
    }
    // 托盘要的服务状态:常驻读 Gateway 的 WatchStatus,交给辅助进程。随进程存活,PINSHUO_UI_TRAY=off 时不起。
    let _watcher = ui.as_ref().filter(|_| !matches!(std::env::var("PINSHUO_UI_TRAY").ok().as_deref(), Some("off" | "0" | "false" | "no"))).and_then(|ui| {
        let ui = ui.clone();
        StatusWatcher::new(&GatewayAddress { target: gateway_target }, move |overview| ui.set_service_overview(&overview), DEFAULT_RETRY_DELAY, DEFAULT_POLL_INTERVAL).ok()
    });
    let mut server = Server::start_full(listener, std::sync::Arc::new(gateway), default_symbol_source(), ui);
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
