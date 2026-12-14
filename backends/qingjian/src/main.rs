//! 拼说青简后端:`qingjian-core` 驱动,只声明拼音能力。
//! 协议层(gRPC 服务、会话、候选快照)是万象后端的库,这里只负责装配青简的 `Engine`。
//! 许可证:链接了青简 Core,整个二进制按 GPL-3.0-or-later 分发。

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use pinshuo_backend_wanxiang::engine::{Engine as ProtoEngine, EngineConfig, Health};
use pinshuo_backend_wanxiang::server::{start, ListenAddr};
use pinshuo_backend_wanxiang::software::file_stamp;
use pinshuo_backend_wanxiang::SoftwareInfo;
use qingjian_core::Engine;
use qingjian_dictionary::Dictionary;

use pinshuo_backend_qingjian::ime::QingjianIme;

/// 构建时的青简源码提交(`backends/qingjian/QINGJIAN_REF`,构建阶段按它检出 `qingjian-src`)。
const QINGJIAN_REF: &str = include_str!("../QINGJIAN_REF");

/// 青简的软件信息:版本是构建时检出的源码提交,数据版本是词库文件的大小和修改日期。
fn software_info(dict: &std::path::Path) -> SoftwareInfo {
    let reference = QINGJIAN_REF.trim();
    SoftwareInfo {
        version: (!reference.is_empty()).then(|| format!("qingjian {}", &reference[..reference.len().min(12)])),
        data_version: file_stamp(dict),
        source: Some("build-ref,file-stamp".to_string()),
    }
}

#[derive(Debug, Parser)]
#[command(name = "pinshuo-backend-qingjian", version, about = "拼说青简后端:qingjian-core 驱动,只提供拼音")]
struct Cli {
    /// 监听地址:unix:/绝对路径,或 tcp:127.0.0.1:端口(只允许回环地址)
    #[arg(long, value_name = "ADDR")]
    listen: ListenAddr,

    /// 引擎标识,写在能力声明里
    #[arg(long, value_name = "ID", default_value = "qingjian")]
    engine_id: String,

    /// 拼音优先级(`param.pinshuo.dev/pinyin-priority`),数字越小越优先
    #[arg(long, value_name = "N", default_value_t = 26)]
    pinyin_priority: u32,

    /// 词库文件(青简的 dict.qj 或 dict.tsv)。镜像里自带青简仓库的样例词库(很小,只够演示),
    /// 真词库用 `tools/release/dicts-fetch.py` 取,运行时只读挂进来
    #[arg(long, value_name = "FILE", default_value = "/usr/share/pinshuo/qingjian/dict.tsv")]
    dict: PathBuf,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.pinyin_priority > 10_000 {
        eprintln!("pinshuo-backend-qingjian: pinyin_priority 须在 0 到 10000 之间");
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
            eprintln!("pinshuo-backend-qingjian: 启动失败: {e}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "pinshuo-backend-qingjian: 监听 {} 引擎 {} 能力 pinyin",
        server.addr(),
        cli.engine_id
    );

    // 词库加载(真词库几十 MB,mmap)放到阻塞线程,期间健康状态是"启动中"。
    let boot = proto.clone();
    let dict = cli.dict.clone();
    tokio::task::spawn_blocking(move || match Dictionary::from_path(&dict) {
        Ok(dictionary) => {
            eprintln!("pinshuo-backend-qingjian: 词库已载入({} 条)", dictionary.len());
            boot.attach(Arc::new(QingjianIme::new(Engine::new(dictionary)).with_software(software_info(&dict))));
        }
        Err(e) => {
            eprintln!("pinshuo-backend-qingjian: 词库载入失败: {e}");
            boot.set_health(Health::DependencyMissing(format!("词库 {} 载入失败", dict.display())));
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
            eprintln!("pinshuo-backend-qingjian: 运行失败: {e}");
            ExitCode::FAILURE
        }
    }
}
