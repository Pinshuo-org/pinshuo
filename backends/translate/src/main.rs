//! Command-line entry point of the translation container adapter.
//!
//! ```text
//! pinshuo-backend-translate --listen unix:/run/pinshuo/translate.sock --engine-id translate \
//!   --llama-server /usr/local/bin/llama-server --model /models/Hy-MT3-1.8B-Q4_K_M.gguf
//! ```
//!
//! Without `--llama-server` the adapter only connects to a server that is already listening on `--llama-addr` (tests, or a server started some other way).
//! Exit codes: 0 normal exit (signal received); 1 run failed (including: the model server exited); 2 invalid argument or value (not started).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use pinshuo_backend_translate::listen::ListenAddr;
use pinshuo_backend_translate::supervisor::Server;
use pinshuo_backend_translate::{Config, Service};
use pinshuo_proto::postprocess::postprocess_service_server::PostprocessServiceServer;
use tokio::net::{TcpListener, UnixListener};
use tokio_stream::wrappers::{TcpListenerStream, UnixListenerStream};
use tonic::transport::Server as GrpcServer;

#[derive(Debug, Parser)]
#[command(
    name = "pinshuo-backend-translate",
    version,
    about = "Pinshuo translation container adapter: serves the completion contract (protocol/postprocess) with a local llama.cpp server running a translation model",
    after_help = "Exit codes: 0 normal exit; 1 run failed; 2 invalid argument or value (not started)."
)]
struct Cli {
    /// Listen address: unix:/absolute/path, or tcp:127.0.0.1:port
    #[arg(long, value_name = "ADDR")]
    listen: ListenAddr,

    /// Engine id, written into the capability declaration
    #[arg(long, value_name = "ID", default_value = "translate")]
    engine_id: String,

    /// Where llama-server listens (loopback only)
    #[arg(long, value_name = "HOST:PORT", default_value = "127.0.0.1:18080")]
    llama_addr: SocketAddr,

    /// Start this llama-server program as a child (needs --model). Without it the adapter only connects to a server on --llama-addr
    #[arg(long, value_name = "PATH", requires = "model")]
    llama_server: Option<PathBuf>,

    /// The GGUF model file. A missing file is reported by the health check as a missing dependency, and no server is started
    #[arg(long, value_name = "PATH")]
    model: Option<PathBuf>,

    /// CPU threads of the model server (4 was measured; 8 did not help)
    #[arg(long, value_name = "N", default_value_t = 4, value_parser = clap::value_parser!(u32).range(1..=64))]
    threads: u32,

    /// Context size of the model server, in tokens
    #[arg(long, value_name = "TOKENS", default_value_t = 2048, value_parser = clap::value_parser!(u32).range(256..=32768))]
    context: u32,

    /// The longest text accepted, in characters
    #[arg(long, value_name = "N", default_value_t = 400)]
    max_chars: usize,

    /// Deadline used when a request has none, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = 2000)]
    default_deadline_ms: u64,

    /// The longest deadline accepted, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = 10_000)]
    max_deadline_ms: u64,
}

fn usage(message: impl std::fmt::Display) -> ExitCode {
    eprintln!("pinshuo-backend-translate: {message}");
    ExitCode::from(2)
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if !cli.llama_addr.ip().is_loopback() {
        return usage("--llama-addr must be a loopback address");
    }
    if let Err(message) = cli.listen.check_available() {
        return usage(message);
    }
    let mut config = Config::new(cli.engine_id.clone(), cli.llama_addr);
    config.model = cli.model.clone();
    config.max_chars = cli.max_chars;
    config.default_deadline = Duration::from_millis(cli.default_deadline_ms);
    config.max_deadline = Duration::from_millis(cli.max_deadline_ms);
    if config.default_deadline > config.max_deadline {
        return usage("--default-deadline-ms is longer than --max-deadline-ms");
    }

    // The model server, when the adapter starts it and there is a model to load. With the file missing nothing is started and the health check says so.
    let mut child = None;
    if let (Some(program), Some(model)) = (&cli.llama_server, &cli.model) {
        if model.is_file() {
            let server = Server { program, model, addr: cli.llama_addr, threads: cli.threads, context: cli.context };
            match server.spawn() {
                Ok(started) => child = Some(started),
                Err(error) => {
                    eprintln!("pinshuo-backend-translate: cannot start {}: {error}", program.display());
                    return ExitCode::from(1);
                }
            }
        } else {
            eprintln!("pinshuo-backend-translate: the model file is not there ({}); serving, and reporting the missing dependency", model.display());
        }
    }

    let service = Service::new(config);
    eprintln!("pinshuo-backend-translate: listening on {} engine {} model server {}", cli.listen, cli.engine_id, cli.llama_addr);
    let router = GrpcServer::builder().add_service(PostprocessServiceServer::new(service));
    // Ends when a signal arrives, or when the model server exits (then the container is restarted).
    let stop = async {
        match child.as_mut() {
            Some(child) => tokio::select! {
                _ = shutdown_signal() => {}
                status = child.wait() => eprintln!("pinshuo-backend-translate: the model server exited ({status:?})"),
            },
            None => shutdown_signal().await,
        }
    };
    let result = match &cli.listen {
        ListenAddr::Tcp(addr) => match TcpListener::bind(addr).await {
            Ok(listener) => router.serve_with_incoming_shutdown(TcpListenerStream::new(listener), stop).await,
            Err(error) => {
                eprintln!("pinshuo-backend-translate: cannot listen on {addr}: {error}");
                return ExitCode::from(1);
            }
        },
        ListenAddr::Unix(path) => match UnixListener::bind(path) {
            Ok(listener) => {
                let result = router.serve_with_incoming_shutdown(UnixListenerStream::new(listener), stop).await;
                let _ = std::fs::remove_file(path);
                result
            }
            Err(error) => {
                eprintln!("pinshuo-backend-translate: cannot listen on {}: {error}", path.display());
                return ExitCode::from(1);
            }
        },
    };
    // The child is killed when it is dropped; a clean signal exit is 0, a server that went away is 1.
    let child_gone = child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))));
    match result {
        Ok(()) if !child_gone => ExitCode::SUCCESS,
        Ok(()) => ExitCode::from(1),
        Err(error) => {
            eprintln!("pinshuo-backend-translate: run failed: {error}");
            ExitCode::from(1)
        }
    }
}
