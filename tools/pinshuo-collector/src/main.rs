//! `pinshuo-collector --gateway unix:/run/pinshuo/export.sock --data-dir /var/lib/pinshuo-collector`

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use pinshuo_collector::{parse_endpoint, run, Config, Stop};

#[derive(Parser)]
#[command(about = "Pinshuo decision-event collector: pulls events from the Gateway's export service and writes them as per-day JSON Lines files (decision 0049)")]
struct Args {
    /// Address of the Gateway export service (export_listen in gateway.toml): unix:/absolute/path or tcp:127.0.0.1:port
    #[arg(long, default_value = "unix:/run/pinshuo/export.sock")]
    gateway: String,
    /// Directory holding the event files and the cursor (created if missing, mode 0700)
    #[arg(long, default_value = "/var/lib/pinshuo-collector")]
    data_dir: PathBuf,
    /// Maximum number of events to pull at once (1 to 1000)
    #[arg(long, default_value_t = 500, value_parser = clap::value_parser!(u32).range(1..=1000))]
    max_events: u32,
    /// When there are no new events, how many milliseconds at most the Gateway waits before replying (0 to 30000)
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
                eprintln!("pinshuo-collector: cannot register SIGTERM: {err}");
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
