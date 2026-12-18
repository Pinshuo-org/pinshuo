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
use pinshuo_gateway::{
    lexicon_offline, Capability, DiscoveryReport, FrontendListener, Gateway, GatewayConfig, OfflineAction, Snapshot,
};

#[derive(Debug, Parser)]
#[command(
    name = "pinshuo-gateway",
    version,
    about = "拼说 Gateway:登记后端、发现能力、健康检查与降级,并提供前端 gRPC 服务"
)]
struct Cli {
    /// 配置文件路径(TOML)。示例见 deploy/gateway.example.toml
    #[arg(
        long,
        value_name = "PATH",
        required_unless_present_any = ["eval_corpus", "lexicon_forget", "lexicon_clear"]
    )]
    config: Option<PathBuf>,
    /// 用评测语料(`gateway.speech_corpus` 记下的文件)重放多引擎语音的合并和投票算法,打印与人当时的选择的对比,然后退出。
    #[arg(long, value_name = "PATH")]
    eval_corpus: Option<PathBuf>,
    /// 删掉个人词库(决策 0037)里文字等于它的全部条目,然后退出。直接改文件,Gateway 正在使用时拒绝。
    /// 有 --config 时按配置里的 lexicon_path 找文件,没有就用默认位置。只打印条数,不打印文字。
    #[arg(long, value_name = "TEXT", conflicts_with_all = ["eval_corpus", "lexicon_clear"])]
    lexicon_forget: Option<String>,
    /// 清空个人词库,然后退出。规则同 --lexicon-forget。
    #[arg(long, conflicts_with = "eval_corpus")]
    lexicon_clear: bool,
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
    if cli.lexicon_forget.is_some() || cli.lexicon_clear {
        return run_lexicon_command(&cli);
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
    // 决策事件导出(决策 0049):配置了 export_listen 才绑定,单独一个地址。失败时 with_export 已撤销前端 socket。
    let listener = match &config.gateway.export_listen {
        Some(address) => match listener.with_export(address).await {
            Ok(listener) => listener,
            Err(err) => {
                eprintln!("导出监听失败:{err}");
                return ExitCode::FAILURE;
            }
        },
        None => listener,
    };
    let socket_path = listener.socket_path().map(|path| path.to_path_buf());
    let export_socket_path = listener.export_socket_path().map(|path| path.to_path_buf());

    let gateway = match Gateway::start(config).await {
        Ok(gateway) => gateway,
        Err(err) => {
            eprintln!("启动失败:{err}");
            // 启动失败时撤销刚绑定的 socket 文件,不留下没有服务的入口。
            for path in socket_path.iter().chain(export_socket_path.iter()) {
                let _ = std::fs::remove_file(path);
            }
            return ExitCode::FAILURE;
        }
    };

    report_discovery(gateway.discovery(), gateway.config().gateway.discover_interval_ms);
    // 登记的数量从登记表读:启动时登记的加上之后周期重扫登记的。
    let backend_count = gateway.registered_ids().len();
    let server = listener.serve(Arc::new(gateway));
    match (server.local_addr(), server.socket_path()) {
        (Some(addr), _) => eprintln!("Gateway 已启动,登记 {backend_count} 个后端,前端监听 {addr}"),
        (None, Some(path)) => eprintln!(
            "Gateway 已启动,登记 {backend_count} 个后端,前端监听 unix:{}",
            path.display()
        ),
        (None, None) => eprintln!("Gateway 已启动,登记 {backend_count} 个后端"),
    }

    match (server.export_local_addr(), server.export_socket_path()) {
        (Some(addr), _) => eprintln!("决策事件导出已开启(用户已同意收集),监听 {addr}"),
        (None, Some(path)) => eprintln!("决策事件导出已开启(用户已同意收集),监听 unix:{}", path.display()),
        (None, None) => {}
    }
    let mut updates = server.gateway().subscribe();
    let mut current = server.gateway().snapshot();
    report_changes(None, &current);
    let mut lists = derived_lists(server.gateway());
    loop {
        tokio::select! {
            _ = interrupt.recv() => break,
            changed = updates.changed() => {
                if changed.is_err() {
                    break;
                }
                let previous = std::mem::replace(&mut current, updates.borrow_and_update().clone());
                report_changes(Some(&previous), &current);
                // 后端连上之后才有声明,列表才变;登记的那一刻列表还没变。
                report_list_changes(server.gateway(), &mut lists);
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

/// 个人词库的离线命令。拿不到文件旁边的锁(Gateway 在用)就拒绝。输出只有条数。
/// 退出码:0 成功;1 失败(正被使用、文件无法解析、写失败);2 配置无效。
fn run_lexicon_command(cli: &Cli) -> ExitCode {
    let setting = match &cli.config {
        Some(path) => match GatewayConfig::load(path) {
            Ok(config) => config.gateway.lexicon_path,
            Err(err) => {
                eprintln!("配置无效:{err}");
                return ExitCode::from(2);
            }
        },
        None => None,
    };
    let action = match &cli.lexicon_forget {
        Some(text) => OfflineAction::Forget(text.clone()),
        None => OfflineAction::Clear,
    };
    match lexicon_offline(setting.as_deref(), &action) {
        Ok((removed, left)) => {
            println!("词库删除了 {removed} 条,剩 {left} 条");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

/// 输出自动登记的结果:登记了谁、跳过了谁和原因、周期重扫的间隔、由登记表自动推导的列表。
/// 没开自动登记时什么也不输出。日志只含后端 id 和列表,不含输入或识别的文字。
fn report_discovery(report: &DiscoveryReport, interval_ms: u64) {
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
    if interval_ms == 0 {
        eprintln!("周期重扫关闭(discover_interval_ms = 0):之后出现的后端不会自动登记");
    } else {
        eprintln!("周期重扫:每 {interval_ms} 毫秒扫描一次目录,之后出现的后端自动登记");
    }
    // 写了列表的不在这里;没写的由登记表推导(自动),之后登记的后端会进入列表。
    let derived: Vec<String> = [("语音", &report.speech_engines), ("拼音", &report.pinyin_engines)]
        .into_iter()
        .filter_map(|(name, list)| list.as_ref().map(|list| format!("{name} [{}]", list.join("、"))))
        .collect();
    if !derived.is_empty() {
        eprintln!("引擎列表由登记表自动推导:{}", derived.join(";"));
    }
}

/// 两组引擎列表:语音、拼音。只读登记表,每次调用都重新算。
fn derived_lists(gateway: &Gateway) -> (Vec<String>, Vec<String>) {
    (
        gateway.engine_list(Capability::Speech),
        gateway.engine_list(Capability::Pinyin),
    )
}

/// 由登记表自动推导的列表变了时记一行,只记变了的那一组。写了列表的不记(它不会变)。
fn report_list_changes(gateway: &Gateway, last: &mut (Vec<String>, Vec<String>)) {
    let now = derived_lists(gateway);
    if now == *last {
        return;
    }
    let report = gateway.discovery();
    if report.speech_engines.is_some() && now.0 != last.0 {
        eprintln!("自动列表变了:语音 [{}]", now.0.join("、"));
    }
    if report.pinyin_engines.is_some() && now.1 != last.1 {
        eprintln!("自动列表变了:拼音 [{}]", now.1.join("、"));
    }
    *last = now;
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
