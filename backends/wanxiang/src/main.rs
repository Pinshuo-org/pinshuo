//! 万象后端的命令行入口。
//!
//! 先起 gRPC 服务,健康状态是"启动中";再在后台线程里检查依赖、启动 librime(首次要部署万象方案,
//! 十几秒)、挂上引擎。启动失败或缺依赖时服务仍在,健康状态报告原因,Gateway 那一路显示失败,其余照常。
//!
//! 退出码:0 正常结束(收到 Ctrl-C);2 参数或取值无效,未启动;1 启动或运行失败。
//! 取值无效时直接报错,不静默改用默认值。
//!
//! 隐私:标准错误里只有状态、数量和路径,没有拼音或候选文字。

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use pinshuo_backend_wanxiang::engine::{Engine, EngineConfig, Health, DEFAULT_PINYIN_PRIORITY};
use pinshuo_backend_wanxiang::rime::{RimeIme, RimeOptions, RimeStartError};
use pinshuo_backend_wanxiang::{start, ListenAddr};

mod auto_phrase;

#[derive(Debug, Parser)]
#[command(
    name = "pinshuo-backend-wanxiang",
    version,
    about = "拼说万象后端:用 librime 驱动万象拼音方案,只提供拼音"
)]
struct Cli {
    /// 监听地址:unix:/绝对路径,或 tcp:127.0.0.1:端口(只允许回环地址)
    #[arg(long, value_name = "ADDR")]
    listen: ListenAddr,

    /// 引擎标识,写在能力声明里
    #[arg(long, value_name = "ID", default_value = "wanxiang")]
    engine_id: String,

    /// 拼音优先级(`param.pinshuo.dev/pinyin-priority`),数字越小越优先,0 到 10000。
    /// 同一个程序跑多个 Rime 方案(万象、雾凇、白霜)时,各实例用它区分排位
    #[arg(long, value_name = "N", default_value_t = DEFAULT_PINYIN_PRIORITY)]
    pinyin_priority: u32,

    /// 用户数据目录,必须可写:万象方案文件、部署产物 build/、用户词库都在这里
    #[arg(long, value_name = "DIR", default_value = "/var/lib/pinshuo/wanxiang")]
    user_data_dir: PathBuf,

    /// 共享数据目录(可只读)。不写就只用用户数据目录
    #[arg(long, value_name = "DIR")]
    shared_data_dir: Option<PathBuf>,

    /// 方案标识
    #[arg(long, value_name = "ID", default_value = "wanxiang")]
    schema: String,

    /// 每次最多取多少个候选
    #[arg(long, value_name = "N", default_value_t = 100)]
    max_candidates: usize,

    /// 读深最多读几页(一页 5 个)。大于 0 时按键只返回第 1 页,更深的候选由 Gateway 在停顿后经 PinyinCandidates 读。
    /// 默认 0(关):librime 在进程内,取全表几乎不花时间,让 Gateway 第一次融合就看到全表,多路优选的第 1 页更准
    #[arg(long, value_name = "N", default_value_t = 0)]
    depth_pages: u32,

    /// librime 的日志级别:0 信息、1 警告、2 错误、3 致命。默认只留错误,免得内容进日志
    #[arg(long, value_name = "N", default_value_t = 2)]
    rime_log_level: i32,

    /// 部署时完整检查(重新编译全部方案)
    #[arg(long)]
    full_check: bool,

    /// 保留万象 auto_phrase 过滤器。镜像默认 false;只影响 wanxiang 方案
    #[arg(
        long,
        env = "PINSHUO_WANXIANG_AUTO_PHRASE",
        default_value_t = true,
        action = clap::ArgAction::Set
    )]
    auto_phrase: bool,
}

impl Cli {
    fn validate(&self) -> Result<(), String> {
        if self.engine_id.trim().is_empty() {
            return Err("engine_id 不能为空".to_string());
        }
        if self.pinyin_priority > 10_000 {
            return Err("pinyin_priority 须在 0 到 10000 之间".to_string());
        }
        if self.schema.trim().is_empty() || self.schema.contains('/') {
            return Err("schema 必须是方案标识,例如 wanxiang".to_string());
        }
        if !(1..=1000).contains(&self.max_candidates) {
            return Err("max_candidates 须在 1 到 1000 之间".to_string());
        }
        if self.depth_pages > 20 {
            return Err("depth_pages 须在 0 到 20 之间".to_string());
        }
        if !(0..=3).contains(&self.rime_log_level) {
            return Err("rime_log_level 须在 0 到 3 之间".to_string());
        }
        self.listen.validate().map_err(|e| e.to_string())
    }

    fn rime_options(&self) -> RimeOptions {
        RimeOptions {
            shared_data_dir: self
                .shared_data_dir
                .clone()
                .unwrap_or_else(|| self.user_data_dir.clone()),
            user_data_dir: self.user_data_dir.clone(),
            schema: self.schema.clone(),
            max_candidates: self.max_candidates,
            log_level: self.rime_log_level,
            full_check: self.full_check,
        }
    }
}

/// 启动输入法并挂到引擎上。阻塞(首次部署要十几秒),在阻塞线程里跑。
fn bring_up(engine: &Engine, options: &RimeOptions, auto_phrase: bool) {
    // 用户目录要能写:部署产物和用户词库都在里面。
    let probe = options.user_data_dir.join("build");
    if let Err(e) = std::fs::create_dir_all(&probe) {
        eprintln!("pinshuo-backend-wanxiang: 用户数据目录不可写: {e}");
        engine.set_health(Health::Failed("用户数据目录不可写".to_string()));
        return;
    }
    let schema_file = format!("{}.schema.yaml", options.schema);
    let has_schema = [&options.user_data_dir, &options.shared_data_dir]
        .iter()
        .any(|dir| Path::new(dir).join(&schema_file).is_file());
    if !has_schema {
        eprintln!("pinshuo-backend-wanxiang: 找不到方案文件 {schema_file}(需要挂载万象数据)");
        engine.set_health(Health::DependencyMissing(format!(
            "找不到万象方案文件 {schema_file},需要把万象数据挂进用户数据目录"
        )));
        return;
    }
    if let Err(e) = auto_phrase::configure(options, auto_phrase) {
        eprintln!("pinshuo-backend-wanxiang: auto_phrase 配置失败: {e}");
        engine.set_health(Health::Failed(format!("auto_phrase 配置失败: {e}")));
        return;
    }
    eprintln!("pinshuo-backend-wanxiang: 启动 librime(首次要部署方案,可能要十几秒)");
    match RimeIme::start(options) {
        Ok(ime) => {
            engine.attach(Arc::new(ime));
            eprintln!("pinshuo-backend-wanxiang: 万象引擎就绪");
        }
        Err(e @ RimeStartError::NotCompiledIn) => {
            eprintln!("pinshuo-backend-wanxiang: {e}");
            engine.set_health(Health::DependencyMissing(e.to_string()));
        }
        Err(e) => {
            eprintln!("pinshuo-backend-wanxiang: 启动失败: {e}");
            engine.set_health(Health::Failed(e.to_string()));
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(msg) = cli.validate() {
        eprintln!("pinshuo-backend-wanxiang: {msg}");
        return ExitCode::from(2);
    }

    let engine = Arc::new(Engine::new(EngineConfig {
        engine_id: cli.engine_id.clone(),
        candidate_depth_pages: cli.depth_pages,
        pinyin_priority: cli.pinyin_priority,
    }));
    let mut server = match start(cli.listen.clone(), engine.clone()).await {
        Ok(server) => server,
        Err(e) => {
            eprintln!("pinshuo-backend-wanxiang: 启动失败: {e}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "pinshuo-backend-wanxiang: 监听 {} 引擎 {} 能力 pinyin",
        server.addr(),
        cli.engine_id
    );

    let options = cli.rime_options();
    let boot_engine = engine.clone();
    tokio::task::spawn_blocking(move || bring_up(&boot_engine, &options, cli.auto_phrase));

    let closed_early = tokio::select! {
        _ = tokio::signal::ctrl_c() => None,
        closed = server.wait_closed() => Some(closed),
    };
    let result = match closed_early {
        None => server.shutdown().await,
        Some(result) => {
            eprintln!("pinshuo-backend-wanxiang: 服务已结束(传输中断)");
            result
        }
    };
    // 引擎(和里面的 librime)随这里的丢弃而收尾。
    drop(engine);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pinshuo-backend-wanxiang: 运行失败: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_phrase_accepts_explicit_boolean_values() {
        for (value, expected) in [("false", false), ("true", true)] {
            let cli = Cli::try_parse_from([
                "pinshuo-backend-wanxiang",
                "--listen",
                "unix:/tmp/test.sock",
                "--auto-phrase",
                value,
            ])
            .unwrap();
            assert_eq!(cli.auto_phrase, expected);
        }
        assert!(Cli::try_parse_from([
            "pinshuo-backend-wanxiang",
            "--listen",
            "unix:/tmp/test.sock",
            "--auto-phrase",
            "invalid",
        ])
        .is_err());
    }
}
