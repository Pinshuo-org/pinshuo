//! 拼说语音适配后端的命令行入口。
//!
//! ```text
//! pinshuo-backend-asr --listen unix:/run/pinshuo/sensevoice.sock --engine-id sensevoice \
//!   --socket /run/asr/api.sock --level-command "parec --raw --format=s16le --rate=8000 --channels=1 --latency-msec=40"
//! ```
//!
//! 退出码:0 正常结束(收到 Ctrl-C);1 运行失败;2 参数或取值无效(未启动)。

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use pinshuo_backend_asr::listen::ListenAddr;
use pinshuo_backend_asr::{Config, Service};
use pinshuo_proto::engine::engine_service_server::EngineServiceServer;
use tokio::net::{TcpListener, UnixListener};
use tokio_stream::wrappers::{TcpListenerStream, UnixListenerStream};
use tonic::transport::Server;

#[derive(Debug, Parser)]
#[command(
    name = "pinshuo-backend-asr",
    version,
    about = "拼说语音适配后端:把 taijie-ime 一族的识别服务(讯飞、本地 SenseVoice、Azure、Qwen3、Fun-ASR 等)按引擎协议暴露为只有语音能力的后端",
    after_help = "退出码:0 正常结束;1 运行失败;2 参数或取值无效(未启动)。"
)]
struct Cli {
    /// 监听地址:unix:/绝对路径,或 tcp:127.0.0.1:端口
    #[arg(long, value_name = "ADDR")]
    listen: ListenAddr,

    /// 引擎标识,写在能力声明里(例如 sensevoice、azure、xunfei、qwen、funasr)
    #[arg(long, value_name = "ID")]
    engine_id: String,

    /// 识别服务的 Unix socket(绝对路径)
    #[arg(long, value_name = "PATH")]
    socket: PathBuf,

    /// 输入电平读者的命令(程序加参数,标准输出须是 s16le 单声道原始音频)。设置后能力声明里有 feature.pinshuo.dev/speech-level
    #[arg(long, value_name = "COMMAND")]
    level_command: Option<String>,

    /// 音频由 Gateway 采集并推来(决策 0045):能力声明里有 feature.pinshuo.dev/audio-input,后端把音频经 `speech.audio` 交给识别服务,
    /// 识别服务须以同样的模式启动(`ASR_AUDIO_INPUT=1`,容器入口脚本会设置),不再自己录麦克风。电平由 Gateway 算,不能与 --level-command 同用
    #[arg(long)]
    audio_input: bool,

    /// 松开之后等 Gateway 的音频送进识别服务的上限(毫秒),只在 --audio-input 时有用
    #[arg(long, value_name = "MS", default_value_t = 3000)]
    audio_drain_max_ms: u64,

    /// 识别服务接受词表:Gateway 下发的热词和术语交给它(方法 vocabulary.set)。设置后能力声明里有 feature.pinshuo.dev/vocabulary
    #[arg(long)]
    vocabulary: bool,

    /// 语音优先级,0 到 10000,数字越小越优先(决策 0029)。Gateway 自动登记时用它排 speech_engines;不写就不声明,按默认 100 排
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(0..=10_000))]
    speech_priority: Option<u32>,

    /// 与识别服务之间一次请求和应答的上限(毫秒)
    #[arg(long, value_name = "MS", default_value_t = 5000)]
    io_timeout_ms: u64,
}

fn usage(message: impl std::fmt::Display) -> ExitCode {
    eprintln!("pinshuo-backend-asr: {message}");
    ExitCode::from(2)
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(message) = cli.listen.check_available() {
        return usage(message);
    }
    let mut config = Config::new(cli.engine_id.clone(), cli.socket.clone());
    config.io_timeout = Duration::from_millis(cli.io_timeout_ms);
    config.vocabulary = cli.vocabulary;
    config.audio_input = cli.audio_input;
    config.audio_drain_max = Duration::from_millis(cli.audio_drain_max_ms);
    config.speech_priority = cli.speech_priority;
    if let Some(text) = &cli.level_command {
        let command: Vec<OsString> = text.split_whitespace().map(OsString::from).collect();
        if command.is_empty() {
            return usage("--level-command 的命令为空");
        }
        config.level_command = Some(command);
    }
    let service = match Service::new(config) {
        Ok(service) => service,
        Err(message) => return usage(message),
    };
    eprintln!(
        "pinshuo-backend-asr: 监听 {} 引擎 {} 服务 {}",
        cli.listen,
        cli.engine_id,
        cli.socket.display()
    );
    let router = Server::builder().add_service(EngineServiceServer::new(service));
    let result = match &cli.listen {
        ListenAddr::Tcp(addr) => match TcpListener::bind(addr).await {
            Ok(listener) => {
                router
                    .serve_with_incoming_shutdown(
                        TcpListenerStream::new(listener),
                        shutdown_signal(),
                    )
                    .await
            }
            Err(error) => {
                eprintln!("pinshuo-backend-asr: 无法监听 {addr}: {error}");
                return ExitCode::from(1);
            }
        },
        ListenAddr::Unix(path) => match UnixListener::bind(path) {
            Ok(listener) => {
                let result = router
                    .serve_with_incoming_shutdown(
                        UnixListenerStream::new(listener),
                        shutdown_signal(),
                    )
                    .await;
                let _ = std::fs::remove_file(path);
                result
            }
            Err(error) => {
                eprintln!("pinshuo-backend-asr: 无法监听 {}: {error}", path.display());
                return ExitCode::from(1);
            }
        },
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("pinshuo-backend-asr: 运行失败: {error}");
            ExitCode::from(1)
        }
    }
}
