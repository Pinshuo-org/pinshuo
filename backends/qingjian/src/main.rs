//! Pinshuo Qingjian backend: driven by `qingjian-core`, declares only the pinyin capability.
//! The protocol layer (gRPC service, sessions, candidate snapshots) is the wanxiang backend library; this file only wires up Qingjian's `Engine`.
//! License: links Qingjian Core, so the whole binary is distributed under GPL-3.0-or-later.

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

/// Qingjian source commit at build time (`backends/qingjian/QINGJIAN_REF`; the build stage checks out `qingjian-src` at this commit).
const QINGJIAN_REF: &str = include_str!("../QINGJIAN_REF");

/// Qingjian software information: the version is the source commit checked out at build time; the data version is the size and modification date of the dictionary file.
fn software_info(dict: &std::path::Path) -> SoftwareInfo {
    let reference = QINGJIAN_REF.trim();
    SoftwareInfo {
        version: (!reference.is_empty()).then(|| format!("qingjian {}", &reference[..reference.len().min(12)])),
        data_version: file_stamp(dict),
        source: Some("build-ref,file-stamp".to_string()),
    }
}

#[derive(Debug, Parser)]
#[command(name = "pinshuo-backend-qingjian", version, about = "Pinshuo Qingjian backend: driven by qingjian-core, provides pinyin only")]
struct Cli {
    /// Listen address: unix:/absolute/path, or tcp:127.0.0.1:port (loopback addresses only)
    #[arg(long, value_name = "ADDR")]
    listen: ListenAddr,

    /// Engine identifier, written into the capability declaration
    #[arg(long, value_name = "ID", default_value = "qingjian")]
    engine_id: String,

    /// Pinyin priority (`param.pinshuo.dev/pinyin-priority`); the lower the number, the higher the priority
    #[arg(long, value_name = "N", default_value_t = 26)]
    pinyin_priority: u32,

    /// Dictionary file (Qingjian's dict.qj or dict.tsv). The image carries the sample dictionary from the Qingjian repository (very small, only enough for a demo),
    /// the real dictionary is fetched with `tools/release/dicts-fetch.py` and mounted read-only at runtime
    #[arg(long, value_name = "FILE", default_value = "/usr/share/pinshuo/qingjian/dict.tsv")]
    dict: PathBuf,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.pinyin_priority > 10_000 {
        eprintln!("pinshuo-backend-qingjian: pinyin_priority must be between 0 and 10000");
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
            eprintln!("pinshuo-backend-qingjian: failed to start: {e}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "pinshuo-backend-qingjian: listening on {} engine {} capability pinyin",
        server.addr(),
        cli.engine_id
    );

    // Loading the dictionary (the real dictionary is tens of MB, mmap'd) runs on a blocking thread; meanwhile health is "starting".
    let boot = proto.clone();
    let dict = cli.dict.clone();
    tokio::task::spawn_blocking(move || match Dictionary::from_path(&dict) {
        Ok(dictionary) => {
            eprintln!("pinshuo-backend-qingjian: dictionary loaded ({} entries)", dictionary.len());
            boot.attach(Arc::new(QingjianIme::new(Engine::new(dictionary)).with_software(software_info(&dict))));
        }
        Err(e) => {
            eprintln!("pinshuo-backend-qingjian: failed to load dictionary: {e}");
            boot.set_health(Health::DependencyMissing(format!("dictionary {} failed to load", dict.display())));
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
            eprintln!("pinshuo-backend-qingjian: run failed: {e}");
            ExitCode::FAILURE
        }
    }
}
