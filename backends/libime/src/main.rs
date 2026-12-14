//! 拼说 libime 后端:libime 驱动,只声明拼音能力。
//! 协议层(gRPC 服务、会话、候选快照)是万象后端的库,这里只负责装配 libime。
//! 许可证:适配代码 Apache-2.0;动态链接 libime(LGPL-2.1-or-later)。

use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use pinshuo_backend_wanxiang::engine::{Engine as ProtoEngine, EngineConfig, Health};
use pinshuo_backend_wanxiang::server::{start, ListenAddr};
use pinshuo_backend_wanxiang::software::read_software_file;

use pinshuo_backend_libime::ime::LibimeIme;

#[derive(Debug, Parser)]
#[command(name = "pinshuo-backend-libime", version, about = "拼说 libime 后端:libime 驱动,只提供拼音")]
struct Cli {
    /// 监听地址:unix:/绝对路径,或 tcp:127.0.0.1:端口(只允许回环地址)
    #[arg(long, value_name = "ADDR")]
    listen: ListenAddr,

    /// 引擎标识,写在能力声明里
    #[arg(long, value_name = "ID", default_value = "libime")]
    engine_id: String,

    /// 拼音优先级(`param.pinshuo.dev/pinyin-priority`),数字越小越优先
    #[arg(long, value_name = "N", default_value_t = 28)]
    pinyin_priority: u32,

    /// libime 的系统拼音词库(二进制 .dict),Fedora 的 libime-data 装在这里
    #[arg(long, value_name = "FILE", default_value = "/usr/share/libime/sc.dict")]
    dict: String,

    /// libime 的语言模型(.lm),同一个包里的 zh_CN.lm
    #[arg(long, value_name = "FILE", default_value = "/usr/lib64/libime/zh_CN.lm")]
    lm: String,

    /// 镜像构建时写下的 libime 发行版包版本(`键=值` 文本,键 `version`、`data-version`、`source`);文件不存在就不报告版本
    #[arg(long, value_name = "FILE", default_value = "/usr/share/pinshuo/software.txt")]
    software_file: String,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.pinyin_priority > 10_000 {
        eprintln!("pinshuo-backend-libime: pinyin_priority 须在 0 到 10000 之间");
        return ExitCode::from(2);
    }

    let proto = Arc::new(ProtoEngine::new(EngineConfig {
        engine_id: cli.engine_id.clone(),
        pinyin_priority: cli.pinyin_priority,
        ..EngineConfig::default()
    }));
    let mut server = match start(cli.listen.clone(), proto.clone()).await {
        Ok(server) => server,
        Err(e) => {
            eprintln!("pinshuo-backend-libime: 启动失败: {e}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!("pinshuo-backend-libime: 监听 {} 引擎 {} 能力 pinyin", server.addr(), cli.engine_id);

    // 词库和语言模型的载入放到阻塞线程,期间健康状态是"启动中"。
    let boot = proto.clone();
    let (dict, lm) = (cli.dict.clone(), cli.lm.clone());
    let software_file = cli.software_file.clone();
    tokio::task::spawn_blocking(move || match LibimeIme::open(&dict, &lm) {
        Ok(ime) => {
            let software = read_software_file(std::path::Path::new(&software_file)).unwrap_or_default();
            let ime = ime.with_software(software);
            eprintln!("pinshuo-backend-libime: 词库和语言模型已载入");
            boot.attach(Arc::new(ime));
        }
        Err(e) => {
            eprintln!("pinshuo-backend-libime: {e}");
            boot.set_health(Health::DependencyMissing(format!("libime 未就绪: {e}")));
        }
    });

    let closed_early = tokio::select! {
        _ = tokio::signal::ctrl_c() => None,
        closed = server.wait_closed() => Some(closed),
    };
    let result = match closed_early {
        None => server.shutdown().await,
        Some(result) => result,
    };
    drop(proto);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pinshuo-backend-libime: 运行失败: {e}");
            ExitCode::FAILURE
        }
    }
}
