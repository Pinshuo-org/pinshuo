//! Gateway 命令行入口。加载配置、绑定前端地址、登记后端、运行后台任务,直到收到 Ctrl-C。
//!
//! 前端地址先绑定:占用、路径已存在、父目录缺失都在接触后端之前报告。
//! 输出只包含能力状态的变化、地址和错误码,不含识别文字或拼音内容。
//!
//! 退出码:0 正常退出(Ctrl-C);1 启动失败(地址绑定失败、后端声明冲突、服务异常);2 命令行或配置无效,未启动。

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use pinshuo_gateway::{DiscoveryReport, FrontendListener, Gateway, GatewayConfig, Snapshot};

#[derive(Debug, Parser)]
#[command(
    name = "pinshuo-gateway",
    version,
    about = "拼说 Gateway:登记后端、发现能力、健康检查与降级,并提供前端 gRPC 服务"
)]
struct Cli {
    /// 配置文件路径(TOML)。示例见 deploy/gateway.example.toml
    #[arg(long, value_name = "PATH", required_unless_present = "eval_corpus")]
    config: Option<PathBuf>,
    /// 用评测语料(`gateway.speech_corpus` 记下的文件)重放多引擎语音的合并和投票算法,打印与人当时的选择的对比,然后退出。
    #[arg(long, value_name = "PATH")]
    eval_corpus: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Some(path) = &cli.eval_corpus {
        return match pinshuo_gateway::evaluate_speech_corpus(path) {
            Ok(report) => {
                print!("{report}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("读不了评测语料 {}:{err}", path.display());
                ExitCode::from(2)
            }
        };
    }
    let Some(config_path) = &cli.config else {
        eprintln!("缺少 --config");
        return ExitCode::from(2);
    };

    let config = match GatewayConfig::load(config_path) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("配置无效:{err}");
            return ExitCode::from(2);
        }
    };
    let listen = config.gateway.listen.clone();
    // 先注册 SIGINT:前端 socket 出现即表示可以接受连接,此后的 Ctrl-C 必须被接住并正常退出。
    // 注册会替换从父进程继承来的"忽略"处置;若在绑定之后才注册,中间到达的信号会被丢弃或直接终止进程。
    let mut interrupt =
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()) {
            Ok(stream) => stream,
            Err(err) => {
                eprintln!("注册 Ctrl-C 处理失败:{err}");
                return ExitCode::FAILURE;
            }
        };

    let listener = match FrontendListener::bind(&listen).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("前端监听失败:{err}");
            return ExitCode::FAILURE;
        }
    };
    let socket_path = listener.socket_path().map(|path| path.to_path_buf());

    let gateway = match Gateway::start(config).await {
        Ok(gateway) => gateway,
        Err(err) => {
            eprintln!("启动失败:{err}");
            // 启动失败时撤销刚绑定的 socket 文件,不留下没有服务的入口。
            if let Some(path) = &socket_path {
                let _ = std::fs::remove_file(path);
            }
            return ExitCode::FAILURE;
        }
    };

    report_discovery(gateway.discovery());
    let backend_count = gateway.config().backend.len();
    let server = listener.serve(Arc::new(gateway));
    match (server.local_addr(), server.socket_path()) {
        (Some(addr), _) => eprintln!("Gateway 已启动,登记 {backend_count} 个后端,前端监听 {addr}"),
        (None, Some(path)) => eprintln!(
            "Gateway 已启动,登记 {backend_count} 个后端,前端监听 unix:{}",
            path.display()
        ),
        (None, None) => eprintln!("Gateway 已启动,登记 {backend_count} 个后端"),
    }

    let mut updates = server.gateway().subscribe();
    let mut current = server.gateway().snapshot();
    report_changes(None, &current);
    loop {
        tokio::select! {
            _ = interrupt.recv() => break,
            changed = updates.changed() => {
                if changed.is_err() {
                    break;
                }
                let previous = std::mem::replace(&mut current, updates.borrow_and_update().clone());
                report_changes(Some(&previous), &current);
            }
        }
    }

    eprintln!("收到退出信号,正在释放会话并停止服务");
    match server.shutdown().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("关闭时出错:{err}");
            ExitCode::FAILURE
        }
    }
}

/// 输出自动登记的结果:登记了谁、跳过了谁和原因、自动生成了什么列表。没开自动登记时什么也不输出。
fn report_discovery(report: &DiscoveryReport) {
    let Some(directory) = &report.directory else {
        return;
    };
    eprintln!(
        "自动登记 {}:新登记 {} 个({})",
        directory.display(),
        report.registered.len(),
        report.registered.join("、")
    );
    for (id, reason) in &report.skipped {
        eprintln!("自动登记跳过 {id}:{reason}");
    }
    if let Some(list) = &report.speech_engines {
        eprintln!("自动生成 speech_engines:[{}]", list.join("、"));
    }
    if let Some(list) = &report.pinyin_engines {
        eprintln!("自动生成 pinyin_engines:[{}]", list.join("、"));
    }
}

/// 输出发生变化的能力状态。
fn report_changes(previous: Option<&Snapshot>, current: &Snapshot) {
    for status in &current.capabilities {
        let before = previous.and_then(|snapshot| snapshot.capability(status.capability));
        if before == Some(status) {
            continue;
        }
        let route = status.route.as_deref().unwrap_or("无");
        eprintln!(
            "能力 {}:{} 路由 {} 原因 {:?} {}",
            status.capability, status.state, route, status.reason, status.detail
        );
    }
}
