//! Pinshuo libime backend: driven by libime, declares only the pinyin capability.
//! The protocol layer (gRPC service, sessions, candidate snapshots) is the wanxiang backend library; this file only wires up libime.
//! License: adapter code Apache-2.0; libime is dynamically linked (LGPL-2.1-or-later).

use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use pinshuo_backend_wanxiang::engine::{Engine as ProtoEngine, EngineConfig, Health};
use pinshuo_backend_wanxiang::server::{start, ListenAddr};
use pinshuo_backend_wanxiang::software::read_software_file;

use pinshuo_backend_libime::ime::LibimeIme;

#[derive(Debug, Parser)]
#[command(name = "pinshuo-backend-libime", version, about = "Pinshuo libime backend: driven by libime, provides pinyin only")]
struct Cli {
    /// Listen address: unix:/absolute/path, or tcp:127.0.0.1:port (loopback addresses only)
    #[arg(long, value_name = "ADDR")]
    listen: ListenAddr,

    /// Engine identifier, written into the capability declaration
    #[arg(long, value_name = "ID", default_value = "libime")]
    engine_id: String,

    /// Pinyin priority (`param.pinshuo.dev/pinyin-priority`); the lower the number, the higher the priority
    #[arg(long, value_name = "N", default_value_t = 28)]
    pinyin_priority: u32,

    /// libime's system pinyin dictionary (binary .dict); Fedora's libime-data installs it here
    #[arg(long, value_name = "FILE", default_value = "/usr/share/libime/sc.dict")]
    dict: String,

    /// libime's language model (.lm); zh_CN.lm in the same package
    #[arg(long, value_name = "FILE", default_value = "/usr/lib64/libime/zh_CN.lm")]
    lm: String,

    /// Version of the libime distribution package written at image build time (`key=value` text, keys `version`, `data-version`, `source`); if the file does not exist, no version is reported
    #[arg(long, value_name = "FILE", default_value = "/usr/share/pinshuo/software.txt")]
    software_file: String,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.pinyin_priority > 10_000 {
        eprintln!("pinshuo-backend-libime: pinyin_priority must be between 0 and 10000");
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
            eprintln!("pinshuo-backend-libime: failed to start: {e}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!("pinshuo-backend-libime: listening on {} engine {} capability pinyin", server.addr(), cli.engine_id);

    // Loading the dictionary and language model runs on a blocking thread; meanwhile health is "starting".
    let boot = proto.clone();
    let (dict, lm) = (cli.dict.clone(), cli.lm.clone());
    let software_file = cli.software_file.clone();
    tokio::task::spawn_blocking(move || match LibimeIme::open(&dict, &lm) {
        Ok(ime) => {
            let software = read_software_file(std::path::Path::new(&software_file)).unwrap_or_default();
            let ime = ime.with_software(software);
            eprintln!("pinshuo-backend-libime: dictionary and language model loaded");
            boot.attach(Arc::new(ime));
        }
        Err(e) => {
            eprintln!("pinshuo-backend-libime: {e}");
            boot.set_health(Health::DependencyMissing(format!("libime not ready: {e}")));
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
            eprintln!("pinshuo-backend-libime: run failed: {e}");
            ExitCode::FAILURE
        }
    }
}
