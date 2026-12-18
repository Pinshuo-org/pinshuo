//! Command-line entry point of the pinshuo speech adapter backend.
//!
//! ```text
//! pinshuo-backend-asr --listen unix:/run/pinshuo/sensevoice.sock --engine-id sensevoice \
//!   --socket /run/asr/api.sock --level-command "parec --raw --format=s16le --rate=8000 --channels=1 --latency-msec=40"
//! ```
//!
//! Exit codes: 0 normal exit (Ctrl-C received); 1 run failed; 2 invalid argument or value (not started).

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
    about = "Pinshuo speech adapter backend: exposes the taijie-ime family of recognition services (iFlytek, local SenseVoice, Azure, Qwen3, Fun-ASR, etc.) as speech-only backends over the engine protocol",
    after_help = "Exit codes: 0 normal exit; 1 run failed; 2 invalid argument or value (not started)."
)]
struct Cli {
    /// Listen address: unix:/absolute/path, or tcp:127.0.0.1:port
    #[arg(long, value_name = "ADDR")]
    listen: ListenAddr,

    /// Engine id, written into the capability declaration (e.g. sensevoice, azure, xunfei, qwen, funasr)
    #[arg(long, value_name = "ID")]
    engine_id: String,

    /// Unix socket of the recognition service (absolute path)
    #[arg(long, value_name = "PATH")]
    socket: PathBuf,

    /// Command of the input-level reader (program plus arguments; its standard output must be raw s16le mono audio). When set, the capability declaration includes feature.pinshuo.dev/speech-level
    #[arg(long, value_name = "COMMAND")]
    level_command: Option<String>,

    /// Audio is captured and pushed by the Gateway (decision 0045): the capability declaration includes feature.pinshuo.dev/audio-input, and the backend hands the audio to the recognition service through `speech.audio`,
    /// which must be started in the same mode (`ASR_AUDIO_INPUT=1`, set by the container entrypoint script) and no longer records the microphone itself. The Gateway computes the level; it cannot be combined with --level-command
    #[arg(long)]
    audio_input: bool,

    /// Upper bound (milliseconds) on how long to wait after release for the Gateway's audio to reach the recognition service; only useful with --audio-input
    #[arg(long, value_name = "MS", default_value_t = 3000)]
    audio_drain_max_ms: u64,

    /// Recognition service accepts a vocabulary: the hotwords and terms the Gateway distributes are handed to it (method vocabulary.set). When set, the capability declaration includes feature.pinshuo.dev/vocabulary
    #[arg(long)]
    vocabulary: bool,

    /// Speech priority, 0 to 10000; a smaller number wins (decision 0029). The Gateway uses it to order speech_engines on automatic registration; if not given it is not declared and ranks at the default 100
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(0..=10_000))]
    speech_priority: Option<u32>,

    /// Upper bound (milliseconds) for one request and reply with the recognition service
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
            return usage("--level-command command is empty");
        }
        config.level_command = Some(command);
    }
    let service = match Service::new(config) {
        Ok(service) => service,
        Err(message) => return usage(message),
    };
    eprintln!(
        "pinshuo-backend-asr: listening on {} engine {} service {}",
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
                eprintln!("pinshuo-backend-asr: cannot listen on {addr}: {error}");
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
                eprintln!("pinshuo-backend-asr: cannot listen on {}: {error}", path.display());
                return ExitCode::from(1);
            }
        },
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("pinshuo-backend-asr: run failed: {error}");
            ExitCode::from(1)
        }
    }
}
