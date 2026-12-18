//! `pinshuo-collector --gateway unix:/run/pinshuo/export.sock --data-dir /var/lib/pinshuo-collector`

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use pinshuo_collector::{parse_endpoint, run, Config, Stop};

#[derive(Parser)]
#[command(about = "拼说决策事件收集服务:从 Gateway 的导出服务拉取事件,写成按天分文件的 JSON Lines(决策 0049)")]
struct Args {
    /// Gateway 导出服务的地址(gateway.toml 的 export_listen):unix:/绝对路径 或 tcp:127.0.0.1:端口
    #[arg(long, default_value = "unix:/run/pinshuo/export.sock")]
    gateway: String,
    /// 事件文件和游标所在目录(不存在时创建,权限 0700)
    #[arg(long, default_value = "/var/lib/pinshuo-collector")]
    data_dir: PathBuf,
    /// 一次最多拉多少条(1 到 1000)
    #[arg(long, default_value_t = 500, value_parser = clap::value_parser!(u32).range(1..=1000))]
    max_events: u32,
    /// 没有新事件时 Gateway 最多等多少毫秒再回(0 到 30000)
    #[arg(long, default_value_t = 20_000, value_parser = clap::value_parser!(u32).range(0..=30_000))]
    wait_ms: u32,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    let endpoint = match parse_endpoint(&args.gateway) {
        Ok(endpoint) => endpoint,
        Err(message) => {
            eprintln!("pinshuo-collector: {message}");
            return ExitCode::from(2);
        }
    };
    let mut config = Config::new(endpoint, args.data_dir);
    config.max_events = args.max_events;
    config.wait_ms = args.wait_ms;

    let stop = Stop::new();
    let on_signal = stop.clone();
    tokio::spawn(async move {
        let mut term = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(term) => term,
            Err(err) => {
                eprintln!("pinshuo-collector: 注册不了 SIGTERM: {err}");
                return;
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
        on_signal.stop();
    });

    match run(config, stop).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("pinshuo-collector: {message}");
            ExitCode::from(1)
        }
    }
}
