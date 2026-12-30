//! Command-line entry point of the Gateway. Loads the config, binds the frontend address, registers backends and runs background tasks, until Ctrl-C is received.
//!
//! The frontend address is bound first: occupied, path already exists, or parent directory missing are all reported before any backend is touched.
//! Output contains only capability-state changes, addresses and error codes, never recognized text or pinyin content.
//!
//! Exit codes: 0 normal exit (Ctrl-C); 1 startup failure (address bind failure, backend declaration conflict, service error); 2 invalid command line or config, not started.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use pinshuo_gateway::{
    lexicon_offline, Capability, DiscoveryReport, FrontendListener, Gateway, GatewayConfig, OfflineAction, Snapshot, Telemetry, Translator,
    VoiceFinalizer,
};

#[derive(Debug, Parser)]
#[command(
    name = "pinshuo-gateway",
    version,
    about = "Pinshuo Gateway: registers backends, discovers capabilities, does health checks and degradation, and serves the frontend gRPC service"
)]
struct Cli {
    /// Path to the config file (TOML). Example: deploy/gateway.example.toml
    #[arg(
        long,
        value_name = "PATH",
        required_unless_present_any = ["eval_corpus", "lexicon_forget", "lexicon_clear"]
    )]
    config: Option<PathBuf>,
    /// Replays the merging and voting algorithm of multi-engine speech over the evaluation corpus (the file recorded by `gateway.speech_corpus`), prints the comparison with the person's choices at the time, then exits.
    #[arg(long, value_name = "PATH")]
    eval_corpus: Option<PathBuf>,
    /// Removes every entry in the personal lexicon (decision 0037) whose text equals the given text, then exits. Edits the file directly; refused while the Gateway is using it.
    /// With --config, the file is found via lexicon_path in the config; otherwise the default location is used. Prints only the count, not the text.
    #[arg(long, value_name = "TEXT", conflicts_with_all = ["eval_corpus", "lexicon_clear"])]
    lexicon_forget: Option<String>,
    /// Clears the personal lexicon, then exits. Same rules as --lexicon-forget.
    #[arg(long, conflicts_with = "eval_corpus")]
    lexicon_clear: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Some(path) = &cli.eval_corpus {
        return match pinshuo_gateway::evaluate_speech_corpus(path) {
            Ok(report) => {
                print!("{report}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("cannot read evaluation corpus {}: {err}", path.display());
                ExitCode::from(2)
            }
        };
    }
    if cli.lexicon_forget.is_some() || cli.lexicon_clear {
        return run_lexicon_command(&cli);
    }
    let Some(config_path) = &cli.config else {
        eprintln!("missing --config");
        return ExitCode::from(2);
    };

    let config = match GatewayConfig::load(config_path) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("invalid config: {err}");
            return ExitCode::from(2);
        }
    };
    let listen = config.gateway.listen.clone();
    // Register SIGINT first: the frontend socket appearing means connections can be accepted, so any Ctrl-C after that must be caught and exit cleanly.
    // Registering replaces the "ignore" disposition inherited from the parent process; if it were registered only after binding, signals arriving in between would be dropped or would kill the process.
    let mut interrupt =
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()) {
            Ok(stream) => stream,
            Err(err) => {
                eprintln!("failed to register Ctrl-C handler: {err}");
                return ExitCode::FAILURE;
            }
        };

    let listener = match FrontendListener::bind(&listen).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("frontend listen failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    // Decision-event export (decision 0049): bound only when export_listen is configured, on its own address. On failure, with_export has already removed the frontend socket.
    let listener = match &config.gateway.export_listen {
        Some(address) => match listener.with_export(address).await {
            Ok(listener) => listener,
            Err(err) => {
                eprintln!("export listen failed: {err}");
                return ExitCode::FAILURE;
            }
        },
        None => listener,
    };
    let socket_path = listener.socket_path().map(|path| path.to_path_buf());
    let export_socket_path = listener.export_socket_path().map(|path| path.to_path_buf());

    let gateway = match Gateway::start(config).await {
        Ok(gateway) => gateway,
        Err(err) => {
            eprintln!("startup failed: {err}");
            // On startup failure, remove the just-bound socket file, so no entry without a service is left behind.
            for path in socket_path.iter().chain(export_socket_path.iter()) {
                let _ = std::fs::remove_file(path);
            }
            return ExitCode::FAILURE;
        }
    };

    report_discovery(gateway.discovery(), gateway.config().gateway.discover_interval_ms);
    // The number of registrations is read from the registry: those registered at startup, plus those registered by the periodic rescan afterwards.
    let backend_count = gateway.registered_ids().len();
    // Voice translation (decisions 0066, 0068 and 0069): wired when it is switched on in gateway.toml or when there is a settings directory for the settings page to switch it on; whether it translates, and
    // with which service, is decided for each utterance. Nothing is contacted here, so a service that cannot be reached
    // (or a key that is not in place yet) is a skipped translation, not a failed start.
    let finalizer: Option<Arc<dyn VoiceFinalizer>> = match Translator::from_config(gateway.config()) {
        Ok(finalizer) => {
            if let Some(provider) = Translator::provider_name(gateway.config()).filter(|_| finalizer.is_some()) {
                eprintln!("voice translation enabled: the text of a translated utterance is sent to the online service {provider}");
            }
            finalizer
        }
        Err(err) => {
            eprintln!("voice translation is configured but cannot be set up: {err}");
            return ExitCode::FAILURE;
        }
    };
    // OpenTelemetry metrics (decision 0087).
    let telemetry = Telemetry::start(gateway.config().gateway.settings_dir.as_deref().map(PathBuf::from));
    let server = listener.serve_with(Arc::new(gateway), finalizer);
    match (server.local_addr(), server.socket_path()) {
        (Some(addr), _) => eprintln!("Gateway started, {backend_count} backends registered, frontend listening on {addr}"),
        (None, Some(path)) => eprintln!(
            "Gateway started, {backend_count} backends registered, frontend listening on unix:{}",
            path.display()
        ),
        (None, None) => eprintln!("Gateway started, {backend_count} backends registered"),
    }

    match (server.export_local_addr(), server.export_socket_path()) {
        (Some(addr), _) => eprintln!("decision-event export enabled (user has consented to collection), listening on {addr}"),
        (None, Some(path)) => eprintln!("decision-event export enabled (user has consented to collection), listening on unix:{}", path.display()),
        (None, None) => {}
    }
    let mut updates = server.gateway().subscribe();
    let mut current = server.gateway().snapshot();
    report_changes(None, &current);
    let mut lists = derived_lists(server.gateway());
    loop {
        tokio::select! {
            _ = interrupt.recv() => break,
            changed = updates.changed() => {
                if changed.is_err() {
                    break;
                }
                let previous = std::mem::replace(&mut current, updates.borrow_and_update().clone());
                report_changes(Some(&previous), &current);
                // Declarations only exist once the backend has connected, so the list changes then; at the moment of registration the list has not changed yet.
                report_list_changes(server.gateway(), &mut lists);
            }
        }
    }

    eprintln!("received exit signal, releasing sessions and stopping service");
    let stopped = server.shutdown().await;
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
    match stopped {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error during shutdown: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Offline commands for the personal lexicon. Refused if the lock next to the file cannot be taken (the Gateway is using it). Output is counts only.
/// Exit codes: 0 success; 1 failure (in use, file cannot be parsed, write failed); 2 invalid config.
fn run_lexicon_command(cli: &Cli) -> ExitCode {
    let setting = match &cli.config {
        Some(path) => match GatewayConfig::load(path) {
            Ok(config) => config.gateway.lexicon_path,
            Err(err) => {
                eprintln!("invalid config: {err}");
                return ExitCode::from(2);
            }
        },
        None => None,
    };
    let action = match &cli.lexicon_forget {
        Some(text) => OfflineAction::Forget(text.clone()),
        None => OfflineAction::Clear,
    };
    match lexicon_offline(setting.as_deref(), &action) {
        Ok((removed, left)) => {
            println!("lexicon: removed {removed} entries, {left} left");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

/// Prints the result of automatic registration: who was registered, who was skipped and why, the periodic rescan interval, and the lists derived automatically from the registry.
/// Prints nothing when automatic registration is off. Logs contain only backend ids and lists, never input or recognized text.
fn report_discovery(report: &DiscoveryReport, interval_ms: u64) {
    let Some(directory) = &report.directory else {
        return;
    };
    eprintln!(
        "auto-registration {}: {} newly registered ({})",
        directory.display(),
        report.registered.len(),
        report.registered.join("、")
    );
    for (id, reason) in &report.skipped {
        eprintln!("auto-registration skipped {id}: {reason}");
    }
    if interval_ms == 0 {
        eprintln!("periodic rescan off (discover_interval_ms = 0): backends that appear later will not be auto-registered");
    } else {
        eprintln!("periodic rescan: scans the directory every {interval_ms} ms; backends that appear later are auto-registered");
    }
    // Lists that are written are not handled here; unwritten ones are derived from the registry (automatically), and backends registered later join the list.
    let derived: Vec<String> = [("speech", &report.speech_engines), ("pinyin", &report.pinyin_engines)]
        .into_iter()
        .filter_map(|(name, list)| list.as_ref().map(|list| format!("{name} [{}]", list.join(", "))))
        .collect();
    if !derived.is_empty() {
        eprintln!("engine lists derived automatically from the registry: {}", derived.join(";"));
    }
}

/// The two engine lists: speech and pinyin. Reads only the registry; recomputed on each call.
fn derived_lists(gateway: &Gateway) -> (Vec<String>, Vec<String>) {
    (
        gateway.engine_list(Capability::Speech),
        gateway.engine_list(Capability::Pinyin),
    )
}

/// When the automatically derived list changes, logs one line, recording only the group that changed. A written list is not logged (it does not change).
fn report_list_changes(gateway: &Gateway, last: &mut (Vec<String>, Vec<String>)) {
    let now = derived_lists(gateway);
    if now == *last {
        return;
    }
    let report = gateway.discovery();
    if report.speech_engines.is_some() && now.0 != last.0 {
        eprintln!("auto list changed: speech [{}]", now.0.join(", "));
    }
    if report.pinyin_engines.is_some() && now.1 != last.1 {
        eprintln!("auto list changed: pinyin [{}]", now.1.join(", "));
    }
    *last = now;
}

/// Prints the capability states whose status changed.
fn report_changes(previous: Option<&Snapshot>, current: &Snapshot) {
    for status in &current.capabilities {
        let before = previous.and_then(|snapshot| snapshot.capability(status.capability));
        if before == Some(status) {
            continue;
        }
        let route = status.route.as_deref().unwrap_or("none");
        eprintln!(
            "capability {}:{} route {} reason {:?} {}",
            status.capability, status.state, route, status.reason, status.detail
        );
    }
}
