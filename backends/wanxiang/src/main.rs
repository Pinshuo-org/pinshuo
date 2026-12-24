//! Command-line entry point of the Wanxiang backend.
//!
//! Starts the gRPC service first, with health "starting"; then, on a background thread, checks dependencies and starts librime (the first run deploys the Wanxiang scheme,
//! which takes over ten seconds), then attaches the engine. If startup fails or a dependency is missing, the service stays up and health reports the reason; the Gateway shows that path as failed, and the rest carries on.
//!
//! Exit codes: 0 normal exit (Ctrl-C received); 2 invalid argument or value, not started; 1 startup or run failure.
//! Invalid values are reported as errors directly; they are never silently replaced by defaults.
//!
//! Privacy: standard error contains only states, counts and paths, never pinyin or candidate text.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use pinshuo_backend_wanxiang::engine::{Engine, EngineConfig, Health, ReplayMode, DEFAULT_PINYIN_PRIORITY};
use pinshuo_backend_wanxiang::rime::{Canary, RimeIme, RimeOptions, RimeStartError};
use pinshuo_backend_wanxiang::{start, ListenAddr};

mod auto_phrase;
mod super_symbols;

#[derive(Debug, Parser)]
#[command(
    name = "pinshuo-backend-wanxiang",
    version,
    about = "Pinshuo Wanxiang backend: drives the Wanxiang pinyin scheme with librime; pinyin only"
)]
struct Cli {
    /// Listen address: unix:/absolute/path, or tcp:127.0.0.1:port (loopback addresses only)
    #[arg(long, value_name = "ADDR")]
    listen: ListenAddr,

    /// Engine identifier, written into the capability declaration
    #[arg(long, value_name = "ID", default_value = "wanxiang")]
    engine_id: String,

    /// Pinyin priority (`param.pinshuo.dev/pinyin-priority`), lower numbers first, 0 to 10000.
    /// When one program runs several Rime schemes (Wanxiang, Rime Ice, Rime Frost), each instance uses this to tell its rank apart
    #[arg(long, value_name = "N", default_value_t = DEFAULT_PINYIN_PRIORITY)]
    pinyin_priority: u32,

    /// User data directory; must be writable: the Wanxiang scheme files, deployment output build/, and the user dictionary all live here
    #[arg(long, value_name = "DIR", default_value = "/var/lib/pinshuo/wanxiang")]
    user_data_dir: PathBuf,

    /// Shared data directory (may be read-only). If not given, only the user data directory is used
    #[arg(long, value_name = "DIR")]
    shared_data_dir: Option<PathBuf>,

    /// Scheme identifier
    #[arg(long, value_name = "ID", default_value = "wanxiang")]
    schema: String,

    /// Maximum number of candidates per query
    #[arg(long, value_name = "N", default_value_t = 100)]
    max_candidates: usize,

    /// Maximum number of pages to read deep (5 per page). When greater than 0, keys return only page 1; deeper candidates are read by the Gateway after a pause via PinyinCandidates.
    /// Default 0 (off): librime runs in-process, so fetching the full table takes almost no time; the Gateway then sees the full table on its first merge, and page 1 of multi-engine ranking is more accurate
    #[arg(long, value_name = "N", default_value_t = 0)]
    depth_pages: u32,

    /// librime log level: 0 info, 1 warning, 2 error, 3 fatal. Only errors are kept by default, so that content does not end up in the logs
    #[arg(long, value_name = "N", default_value_t = 2)]
    rime_log_level: i32,

    /// Full check at deploy time (recompile all schemes)
    #[arg(long)]
    full_check: bool,

    /// Keep the Wanxiang auto_phrase filter. Defaults to false in the image; affects only the wanxiang scheme
    #[arg(
        long,
        env = "PINSHUO_WANXIANG_AUTO_PHRASE",
        default_value_t = true,
        action = clap::ArgAction::Set
    )]
    auto_phrase: bool,
}

impl Cli {
    fn validate(&self) -> Result<(), String> {
        if self.engine_id.trim().is_empty() {
            return Err("engine_id must not be empty".to_string());
        }
        if self.pinyin_priority > 10_000 {
            return Err("pinyin_priority must be between 0 and 10000".to_string());
        }
        if self.schema.trim().is_empty() || self.schema.contains('/') {
            return Err("schema must be a scheme identifier, e.g. wanxiang".to_string());
        }
        if !(1..=1000).contains(&self.max_candidates) {
            return Err("max_candidates must be between 1 and 1000".to_string());
        }
        if self.depth_pages > 20 {
            return Err("depth_pages must be between 0 and 20".to_string());
        }
        if !(0..=3).contains(&self.rime_log_level) {
            return Err("rime_log_level must be between 0 and 3".to_string());
        }
        self.listen.validate().map_err(|e| e.to_string())
    }

    fn rime_options(&self) -> RimeOptions {
        RimeOptions {
            shared_data_dir: self
                .shared_data_dir
                .clone()
                .unwrap_or_else(|| self.user_data_dir.clone()),
            user_data_dir: self.user_data_dir.clone(),
            schema: self.schema.clone(),
            max_candidates: self.max_candidates,
            log_level: self.rime_log_level,
            full_check: self.full_check,
            canary: canary_for(&self.schema),
        }
    }
}

/// The built-in check of each scheme this backend knows (see `Canary`). A scheme that is not listed is not checked, and the log says so.
/// The full-pinyin ids are the ones Wanxiang and Rime Ice use; `nihao` gives `你好` on both. Flypy's `nihc` is the same word in double keys.
fn canary_for(schema: &str) -> Option<Canary> {
    match schema {
        "wanxiang" | "rime_ice" => Some(Canary { keys: "nihao", text: "你好" }),
        "double_pinyin_flypy" => Some(Canary { keys: "nihc", text: "你好" }),
        _ => None,
    }
}

/// Starts the IME and attaches it to the engine. Blocking (the first deployment takes over ten seconds), so it runs on a blocking thread.
fn bring_up(engine: &Engine, options: &RimeOptions, auto_phrase: bool) {
    // The user directory must be writable: deployment output and the user dictionary live there.
    let probe = options.user_data_dir.join("build");
    if let Err(e) = std::fs::create_dir_all(&probe) {
        eprintln!("pinshuo-backend-wanxiang: user data directory is not writable: {e}");
        engine.set_health(Health::Failed("user data directory is not writable".to_string()));
        return;
    }
    let schema_file = format!("{}.schema.yaml", options.schema);
    let has_schema = [&options.user_data_dir, &options.shared_data_dir]
        .iter()
        .any(|dir| Path::new(dir).join(&schema_file).is_file());
    if !has_schema {
        eprintln!("pinshuo-backend-wanxiang: scheme file {schema_file} not found (Wanxiang data must be mounted)");
        engine.set_health(Health::DependencyMissing(format!(
            "Wanxiang scheme file {schema_file} not found; mount the Wanxiang data into the user data directory"
        )));
        return;
    }
    if let Err(e) = auto_phrase::configure(options, auto_phrase) {
        eprintln!("pinshuo-backend-wanxiang: auto_phrase configuration failed: {e}");
        engine.set_health(Health::Failed(format!("auto_phrase configuration failed: {e}")));
        return;
    }
    // Only saves memory and time, so a custom file it cannot edit does not stop the engine.
    if let Err(e) = super_symbols::configure(options) {
        eprintln!("pinshuo-backend-wanxiang: super_symbols kept: {e}");
    }
        eprintln!("pinshuo-backend-wanxiang: starting librime (the first run deploys the scheme, which can take over ten seconds)");
    match RimeIme::start(options) {
        Ok(ime) => {
            engine.attach(Arc::new(ime));
            // Ready means the scheme passed its check (when it has one); a scheme without a check is reported as unchecked, not as verified.
            if options.canary.is_some() {
                eprintln!("pinshuo-backend-wanxiang: Wanxiang engine ready (scheme check passed)");
            } else {
                eprintln!(
                    "pinshuo-backend-wanxiang: Wanxiang engine ready (scheme {} has no built-in check, so it is not verified)",
                    options.schema
                );
            }
        }
        Err(e @ RimeStartError::NotCompiledIn) => {
            eprintln!("pinshuo-backend-wanxiang: {e}");
            engine.set_health(Health::DependencyMissing(e.to_string()));
        }
        Err(e) => {
            eprintln!("pinshuo-backend-wanxiang: startup failed: {e}");
            engine.set_health(Health::Failed(e.to_string()));
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(msg) = cli.validate() {
        eprintln!("pinshuo-backend-wanxiang: {msg}");
        return ExitCode::from(2);
    }

    let engine = Arc::new(Engine::new(EngineConfig {
        engine_id: cli.engine_id.clone(),
        candidate_depth_pages: cli.depth_pages,
        pinyin_priority: cli.pinyin_priority,
        replay: ReplayMode::for_schema(&cli.schema),
    }));
    let mut server = match start(cli.listen.clone(), engine.clone()).await {
        Ok(server) => server,
        Err(e) => {
            eprintln!("pinshuo-backend-wanxiang: startup failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "pinshuo-backend-wanxiang: listening on {} engine {} capability pinyin",
        server.addr(),
        cli.engine_id
    );

    let options = cli.rime_options();
    let boot_engine = engine.clone();
    tokio::task::spawn_blocking(move || bring_up(&boot_engine, &options, cli.auto_phrase));

    let closed_early = tokio::select! {
        _ = tokio::signal::ctrl_c() => None,
        closed = server.wait_closed() => Some(closed),
    };
    let result = match closed_early {
        None => server.shutdown().await,
        Some(result) => {
            eprintln!("pinshuo-backend-wanxiang: service ended (transport interrupted)");
            result
        }
    };
    // The engine (and the librime inside it) shuts down when it is dropped here.
    drop(engine);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pinshuo-backend-wanxiang: run failed: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_schemas_are_checked_and_double_pinyin_replays_keystrokes() {
        assert_eq!(canary_for("double_pinyin_flypy").map(|c| c.text), Some("你好"));
        assert!(canary_for("wanxiang").is_some());
        assert_eq!(canary_for("mini"), None, "a scheme without a built-in check is not claimed as verified");

        let cli = Cli::try_parse_from([
            "pinshuo-backend-wanxiang",
            "--listen",
            "unix:/tmp/test.sock",
            "--schema",
            "double_pinyin_flypy",
        ])
        .unwrap();
        assert_eq!(cli.rime_options().canary.map(|c| c.keys), Some("nihc"));
        assert_eq!(ReplayMode::for_schema(&cli.schema), ReplayMode::Keystrokes);
    }

    #[test]
    fn auto_phrase_accepts_explicit_boolean_values() {
        for (value, expected) in [("false", false), ("true", true)] {
            let cli = Cli::try_parse_from([
                "pinshuo-backend-wanxiang",
                "--listen",
                "unix:/tmp/test.sock",
                "--auto-phrase",
                value,
            ])
            .unwrap();
            assert_eq!(cli.auto_phrase, expected);
        }
        assert!(Cli::try_parse_from([
            "pinshuo-backend-wanxiang",
            "--listen",
            "unix:/tmp/test.sock",
            "--auto-phrase",
            "invalid",
        ])
        .is_err());
    }
}
