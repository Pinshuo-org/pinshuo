//! `pinshuo-records --data-dir ~/.local/share/pinshuo/collector --listen 127.0.0.1:8787 --web-dir records/web/dist`

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use pinshuo_records::{router, AppState};

#[derive(Parser)]
#[command(
    about = "拼说记录中心:读收集服务写下的决策事件,按天统计输入输出,提供只读 API 和统计页面(决策 0050)"
)]
struct Args {
    /// 收集服务的数据目录(里面的 events-*.jsonl),只读
    #[arg(long, default_value = "/var/lib/pinshuo-collector")]
    data_dir: PathBuf,
    /// 监听地址。没有认证,默认只在回环上;容器里要写 0.0.0.0 并由 compose 只发布到宿主的回环
    #[arg(long, default_value = "127.0.0.1:8787")]
    listen: SocketAddr,
    /// 统计页面的构建产物目录(records/web/dist);不给则只提供 API
    #[arg(long)]
    web_dir: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    if let Some(dir) = &args.web_dir {
        if !dir.join("index.html").is_file() {
            eprintln!(
                "pinshuo-records: {} 里没有 index.html,先构建页面(records/web:pnpm build)",
                dir.display()
            );
            return ExitCode::from(2);
        }
    }
    let listener = match tokio::net::TcpListener::bind(args.listen).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("pinshuo-records: 绑定不了 {}: {err}", args.listen);
            return ExitCode::from(1);
        }
    };
    eprintln!("pinshuo-records 监听 {}", args.listen);
    let app = router(AppState::new(args.data_dir, args.web_dir));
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
