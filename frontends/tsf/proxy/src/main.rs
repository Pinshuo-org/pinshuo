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
    run(gateway, pipe_name)
}

#[cfg(windows)]
fn run(gateway: TonicGateway, pipe_name: String) -> ExitCode {
    use pinshuo_tsf_proxy::server::Server;
    use pinshuo_tsf_proxy::winpipe::{install_ctrl_handler, PipeListener};

    let listener = match PipeListener::create(&pipe_name) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("pinshuo-proxy: {e}");
            return ExitCode::from(1);
        }
    };
    let mut server = Server::start(listener, std::sync::Arc::new(gateway));
    install_ctrl_handler(server.quit_handle());
    eprintln!("pinshuo-proxy: listening");
    server.wait();
    server.stop();
    ExitCode::SUCCESS
}

#[cfg(not(windows))]
fn run(_gateway: TonicGateway, _pipe_name: String) -> ExitCode {
    eprintln!("pinshuo-proxy: the named-pipe server only exists on Windows; the logic is tested through the library on this platform");
    ExitCode::from(2)
}
