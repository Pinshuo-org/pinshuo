//! `pinshuo-records --data-dir ~/.local/share/pinshuo/collector --listen 127.0.0.1:8787 --web-dir records/web/dist`

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use pinshuo_records::{router, AppState};

#[derive(Parser)]
#[command(
    about = "Pinshuo records center: reads the decision events written by the collector, counts input and output per day, and serves a read-only API and statistics page (decision 0050)"
)]
struct Args {
    /// Data directory of the collector (its events-*.jsonl), read-only
    #[arg(long, default_value = "/var/lib/pinshuo-collector")]
    data_dir: PathBuf,
    /// Listen address. No authentication; defaults to loopback only. In a container, use 0.0.0.0 and let compose publish only to the host's loopback
    #[arg(long, default_value = "127.0.0.1:8787")]
    listen: SocketAddr,
    /// Build output directory of the statistics page (records/web/dist); without it only the API is served
    #[arg(long)]
    web_dir: Option<PathBuf>,
    /// The retained speech audio store (decision 0056), read-only. With it the utterances page lists utterances with their text and plays them (decision 0058)
    #[arg(long)]
    audio_dir: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    if let Some(dir) = &args.web_dir {
        if !dir.join("index.html").is_file() {
            eprintln!(
                "pinshuo-records: no index.html in {}, build the page first (records/web: pnpm build)",
                dir.display()
            );
            return ExitCode::from(2);
        }
    }
    let listener = match tokio::net::TcpListener::bind(args.listen).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("pinshuo-records: cannot bind {}: {err}", args.listen);
            return ExitCode::from(1);
        }
    };
    eprintln!("pinshuo-records listening on {}", args.listen);
    let app = router(AppState::new(args.data_dir, args.web_dir).with_audio_dir(args.audio_dir));
    let shutdown = async {
        let mut term =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async { match term.as_mut() { Some(t) => { t.recv().await; } None => std::future::pending().await } } => {}
        }
    };
    match axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("pinshuo-records: {err}");
            ExitCode::from(1)
        }
    }
}
