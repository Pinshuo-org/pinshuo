//! 假后端的命令行入口。容器里用它设置监听地址、能力、延迟和故障。
//!
//! 退出码:0 正常结束(收到 Ctrl-C,或按配置断开);2 参数或取值无效,未启动;1 启动或运行失败。
//! 取值无效时直接报错,不静默改用默认值或其他传输。

use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, ValueEnum};
use pinshuo_backend_fake::{
    start, FakeConfig, FakeResources, Faults, HealthConfig, HealthState, ListenAddr, SpeechConfig,
};
use pinshuo_proto::Capability;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CapabilityArg {
    Pinyin,
    Speech,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum HealthArg {
    Ready,
    Degraded,
    Unavailable,
}

#[derive(Debug, Parser)]
#[command(
    name = "pinshuo-backend-fake",
    version,
    about = "拼说假后端:确定性的拼音和语音引擎,可注入延迟与失败,供测试使用"
)]
struct Cli {
    /// 监听地址:unix:/绝对路径,或 tcp:127.0.0.1:端口(只允许回环地址)
    #[arg(long, value_name = "ADDR")]
    listen: ListenAddr,

    /// 引擎标识,用于日志和配置
    #[arg(long, value_name = "ID", default_value = "fake")]
    engine_id: String,

    /// 声明的能力。可逗号分隔,也可重复给出。缺省为 pinyin 和 speech 两项
    #[arg(long = "capability", value_name = "CAP", value_enum, value_delimiter = ',')]
    capabilities: Vec<CapabilityArg>,

    /// 健康状态:ready、degraded 或 unavailable
    #[arg(long, value_name = "STATE", value_enum, default_value_t = HealthArg::Ready)]
    health: HealthArg,

    /// 健康状态的简短说明(给人看,不含识别文字)
    #[arg(long, value_name = "TEXT", default_value = "")]
    health_detail: String,

    /// 每个 RPC 固定延迟的毫秒数
    #[arg(long, value_name = "MS", default_value_t = 0)]
    delay_ms: u64,

    /// 第 N 次 RPC 调用(含)之后的调用返回 UNAVAILABLE;计数针对所有 RPC,从 1 开始
    #[arg(long, value_name = "N")]
    fail_after_calls: Option<u64>,

    /// 引擎不可用:会话类 RPC 返回 ENGINE_UNAVAILABLE,健康状态报告不可用
    #[arg(long)]
    engine_unavailable: bool,

    /// 启动后经过这么多毫秒就断开(关闭监听和全部连接)
    #[arg(long, value_name = "MS")]
    disconnect_after_ms: Option<u64>,

    /// 语音松开后最终返回的文字(固定不变,不写入日志)
    #[arg(long, value_name = "TEXT")]
    speech_final_text: Option<String>,

    /// 无语音:松开后不返回草稿和最终结果,直接返回 no_speech
    #[arg(long)]
    speech_no_speech: bool,

    /// 声明并提供输入电平:录音中依次返回 0.2、0.4、0.6、0.8,再循环
    #[arg(long)]
    speech_level: bool,

    /// 声明接受词表(SetVocabulary),收到的词表只记在内存里
    #[arg(long)]
    vocabulary: bool,

    /// 声明特性 resource-usage,健康检查里报告固定的资源占用(内存 64 MiB、4 个进程、数据 8 MiB,CPU 50%)
    #[arg(long)]
    resource_usage: bool,

    /// 松开前后先返回 pending 的轮询次数
    #[arg(long, value_name = "N")]
    speech_pending_polls: Option<u32>,

    /// pending 之后返回的草稿次数
    #[arg(long, value_name = "N")]
    speech_draft_count: Option<u32>,
}

impl Cli {
    /// 把命令行取值整理成配置。取值无效时返回错误说明,不回退到默认值。
    fn to_config(&self) -> Result<FakeConfig, String> {
        let requested: Vec<CapabilityArg> = if self.capabilities.is_empty() {
            vec![CapabilityArg::Pinyin, CapabilityArg::Speech]
        } else {
            self.capabilities.clone()
        };
        let mut capabilities: Vec<Capability> = Vec::new();
        for arg in requested {
            let cap = match arg {
                CapabilityArg::Pinyin => Capability::Pinyin,
                CapabilityArg::Speech => Capability::Speech,
            };
            if !capabilities.contains(&cap) {
                capabilities.push(cap);
            }
        }

        let mut speech = SpeechConfig::default();
        if let Some(text) = &self.speech_final_text {
            speech.final_text = text.clone();
        }
        speech.no_speech = self.speech_no_speech;
        speech.level = self.speech_level;
        if let Some(n) = self.speech_pending_polls {
            speech.pending_polls = n;
        }
        if let Some(n) = self.speech_draft_count {
            speech.draft_count = n;
        }

        let state = match self.health {
            HealthArg::Ready => HealthState::Ready,
            HealthArg::Degraded => HealthState::Degraded,
            HealthArg::Unavailable => HealthState::Unavailable,
        };

        let config = FakeConfig {
            engine_id: self.engine_id.clone(),
            capabilities,
            health: HealthConfig {
                state,
                detail: self.health_detail.clone(),
            },
            speech,
            supports_vocabulary: self.vocabulary,
            pinyin_lexicon: Vec::new(),
            apostrophe_preedit: false,
            candidate_depth_pages: 0,
            priorities: Vec::new(),
            self_learning: false,
            key_batch: false,
            resource_usage: self.resource_usage.then(|| FakeResources {
                memory_bytes: 64 * 1024 * 1024,
                memory_limit_bytes: 0,
                pids: 4,
                disk_bytes: 8 * 1024 * 1024,
            }),
            faults: Faults {
                delay: Duration::from_millis(self.delay_ms),
                fail_after_calls: self.fail_after_calls,
                engine_unavailable: self.engine_unavailable,
                disconnect_after: self.disconnect_after_ms.map(Duration::from_millis),
            },
        };
        config.validate().map_err(|e| e.to_string())?;
        Ok(config)
    }
}

fn capability_names(config: &FakeConfig) -> String {
    config
        .capabilities
        .iter()
        .map(|c| match c {
            Capability::Pinyin => "pinyin",
            Capability::Speech => "speech",
        })
        .collect::<Vec<_>>()
        .join(",")
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    let config = match cli.to_config() {
        Ok(config) => config,
        Err(msg) => {
            eprintln!("pinshuo-backend-fake: {msg}");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = cli.listen.validate() {
        eprintln!("pinshuo-backend-fake: {e}");
        return ExitCode::from(2);
    }

    let mut server = match start(cli.listen.clone(), config.clone()).await {
        Ok(server) => server,
        Err(e) => {
            eprintln!("pinshuo-backend-fake: 启动失败: {e}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "pinshuo-backend-fake: 监听 {} 引擎 {} 能力 {} 健康 {:?}",
        server.addr(),
        config.engine_id,
        capability_names(&config),
        config.health.state,
    );

    // 等待 Ctrl-C,或按配置断开。两种情况都正常结束。
    let closed_early = tokio::select! {
        _ = tokio::signal::ctrl_c() => None,
        closed = server.wait_closed() => Some(closed),
    };
    let result = match closed_early {
        None => server.shutdown().await,
        Some(result) => {
            eprintln!("pinshuo-backend-fake: 服务已结束(按配置断开或传输中断)");
            result
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pinshuo-backend-fake: 运行失败: {e}");
            ExitCode::FAILURE
        }
    }
}
