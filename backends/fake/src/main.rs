//! Command-line entry point for the fake backend. In containers, it sets the listen address, capabilities, latency and faults.
//!
//! Exit codes: 0 normal end (Ctrl-C, or disconnected as configured); 2 invalid arguments or values, not started; 1 startup or run failure.
//! Invalid values are reported as errors and never silently replaced with defaults or another transport.

use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, ValueEnum};
use pinshuo_backend_fake::{
    start, FakeConfig, FakeResources, Faults, HealthConfig, HealthState, ListenAddr, SpeechConfig,
};
use pinshuo_proto::Capability;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CapabilityArg {
    Pinyin,
    Speech,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum HealthArg {
    Ready,
    Degraded,
    Unavailable,
}

#[derive(Debug, Parser)]
#[command(
    name = "pinshuo-backend-fake",
    version,
    about = "Pinshuo fake backend: deterministic pinyin and speech engines with injectable latency and failures, for tests"
)]
struct Cli {
    /// Listen address: unix:/absolute/path, or tcp:127.0.0.1:port (loopback addresses only)
    #[arg(long, value_name = "ADDR")]
    listen: ListenAddr,

    /// Engine identifier, used in logs and configuration
    #[arg(long, value_name = "ID", default_value = "fake")]
    engine_id: String,

    /// Declared capabilities. Comma-separated or repeated. Defaults to both pinyin and speech
    #[arg(long = "capability", value_name = "CAP", value_enum, value_delimiter = ',')]
    capabilities: Vec<CapabilityArg>,

    /// Health state: ready, degraded or unavailable
    #[arg(long, value_name = "STATE", value_enum, default_value_t = HealthArg::Ready)]
    health: HealthArg,

    /// Short health detail (for humans; contains no recognized text)
    #[arg(long, value_name = "TEXT", default_value = "")]
    health_detail: String,

    /// Fixed delay for each RPC, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = 0)]
    delay_ms: u64,

    /// Calls from the Nth RPC call onward (inclusive) return UNAVAILABLE; counting covers all RPCs, starting at 1
    #[arg(long, value_name = "N")]
    fail_after_calls: Option<u64>,

    /// Engine unavailable: session RPCs return ENGINE_UNAVAILABLE, and health reports unavailable
    #[arg(long)]
    engine_unavailable: bool,

    /// Disconnect (close the listener and all connections) this many milliseconds after startup
    #[arg(long, value_name = "MS")]
    disconnect_after_ms: Option<u64>,

    /// Final text returned after release (fixed, never written to logs)
    #[arg(long, value_name = "TEXT")]
    speech_final_text: Option<String>,

    /// No speech: after release, returns no_speech directly, with no drafts or final result
    #[arg(long)]
    speech_no_speech: bool,

    /// Declares and provides the input level: while recording, returns 0.2, 0.4, 0.6, 0.8 in turn, then repeats
    #[arg(long)]
    speech_level: bool,

    /// Declares vocabulary acceptance (SetVocabulary); a received vocabulary is kept in memory only
    #[arg(long)]
    vocabulary: bool,

    /// Declares the resource-usage feature; health checks report fixed resource usage (64 MiB memory, 4 processes, 8 MiB data, 50% CPU)
    #[arg(long)]
    resource_usage: bool,

    /// Number of polls that return pending first, both before and after release
    #[arg(long, value_name = "N")]
    speech_pending_polls: Option<u32>,

    /// Number of drafts returned after the pending polls
    #[arg(long, value_name = "N")]
    speech_draft_count: Option<u32>,
}

impl Cli {
    /// Turns command-line values into a configuration. Invalid values return an error message and never fall back to defaults.
    fn to_config(&self) -> Result<FakeConfig, String> {
        let requested: Vec<CapabilityArg> = if self.capabilities.is_empty() {
            vec![CapabilityArg::Pinyin, CapabilityArg::Speech]
        } else {
            self.capabilities.clone()
        };
        let mut capabilities: Vec<Capability> = Vec::new();
        for arg in requested {
            let cap = match arg {
                CapabilityArg::Pinyin => Capability::Pinyin,
                CapabilityArg::Speech => Capability::Speech,
            };
            if !capabilities.contains(&cap) {
                capabilities.push(cap);
            }
        }

        let mut speech = SpeechConfig::default();
        if let Some(text) = &self.speech_final_text {
            speech.final_text = text.clone();
        }
        speech.no_speech = self.speech_no_speech;
        speech.level = self.speech_level;
        if let Some(n) = self.speech_pending_polls {
            speech.pending_polls = n;
        }
        if let Some(n) = self.speech_draft_count {
            speech.draft_count = n;
        }

        let state = match self.health {
            HealthArg::Ready => HealthState::Ready,
            HealthArg::Degraded => HealthState::Degraded,
            HealthArg::Unavailable => HealthState::Unavailable,
        };

        let config = FakeConfig {
            engine_id: self.engine_id.clone(),
            capabilities,
            health: HealthConfig {
                state,
                detail: self.health_detail.clone(),
            },
            speech,
            supports_vocabulary: self.vocabulary,
            pinyin_lexicon: Vec::new(),
            apostrophe_preedit: false,
            candidate_depth_pages: 0,
            priorities: Vec::new(),
            self_learning: false,
            key_batch: false,
            resource_usage: self.resource_usage.then(|| FakeResources {
                memory_bytes: 64 * 1024 * 1024,
                memory_limit_bytes: 0,
                pids: 4,
                disk_bytes: 8 * 1024 * 1024,
            }),
            faults: Faults {
                delay: Duration::from_millis(self.delay_ms),
                fail_after_calls: self.fail_after_calls,
                engine_unavailable: self.engine_unavailable,
                disconnect_after: self.disconnect_after_ms.map(Duration::from_millis),
            },
        };
        config.validate().map_err(|e| e.to_string())?;
        Ok(config)
    }
}

fn capability_names(config: &FakeConfig) -> String {
    config
        .capabilities
        .iter()
        .map(|c| match c {
            Capability::Pinyin => "pinyin",
            Capability::Speech => "speech",
        })
        .collect::<Vec<_>>()
        .join(",")
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    let config = match cli.to_config() {
        Ok(config) => config,
        Err(msg) => {
            eprintln!("pinshuo-backend-fake: {msg}");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = cli.listen.validate() {
        eprintln!("pinshuo-backend-fake: {e}");
        return ExitCode::from(2);
    }

    let mut server = match start(cli.listen.clone(), config.clone()).await {
        Ok(server) => server,
        Err(e) => {
            eprintln!("pinshuo-backend-fake: failed to start: {e}");
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "pinshuo-backend-fake: listening on {} engine {} capabilities {} health {:?}",
        server.addr(),
        config.engine_id,
        capability_names(&config),
        config.health.state,
    );

    // Wait for Ctrl-C, or for the configured disconnect. Both cases end normally.
    let closed_early = tokio::select! {
        _ = tokio::signal::ctrl_c() => None,
        closed = server.wait_closed() => Some(closed),
    };
    let result = match closed_early {
        None => server.shutdown().await,
        Some(result) => {
            eprintln!("pinshuo-backend-fake: service ended (disconnected as configured, or transport interrupted)");
            result
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pinshuo-backend-fake: run failed: {e}");
            ExitCode::FAILURE
        }
    }
}
