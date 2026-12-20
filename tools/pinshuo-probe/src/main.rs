//! `pinshuo-probe`: checks whether a pinyin or voice backend conforms to the engine protocol.
//!
//! Exit codes: 0 no failures; 1 failures (with `--strict`, warnings count too); 2 invalid arguments or the backend cannot be reached.

use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, ValueEnum};
use pinshuo_probe::{connect, run, Expectation, Options, Profile, Target};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ProfileArg {
    /// Check according to the capabilities the backend declares
    Auto,
    /// Check only declarations and health
    Declaration,
    /// Declarations, health and pinyin (the backend must declare pinyin)
    Pinyin,
    /// Declarations, health and voice (the backend must declare voice)
    Speech,
    /// Require both pinyin and voice
    Full,
    /// A completion container (translation): declarations, health and Complete; speaks pinshuo.postprocess.v1, not the engine protocol
    Postprocess,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum FormatArg {
    Text,
    Json,
}

#[derive(Debug, Parser)]
#[command(
    name = "pinshuo-probe",
    version,
    about = "Pinshuo backend checker: checks whether the backend's declarations and behavior conform to the engine protocol (protocol/engine)"
)]
struct Cli {
    /// Backend address: unix:/absolute/path, or tcp:host:port
    #[arg(value_name = "ADDR")]
    address: Target,

    /// Which parts to check
    #[arg(long, value_enum, default_value_t = ProfileArg::Auto)]
    profile: ProfileArg,

    /// Annotation or label that must be present in the declaration, `key` or `key=value`; may be repeated. For example feature.pinshuo.dev/candidate-depth=1
    #[arg(long = "require", value_name = "KEY[=VALUE]")]
    require: Vec<Expectation>,

    /// Content check: `pinyin=text`; after typing this pinyin, the candidates should include this text; may be repeated. Default check: nihao=你好
    #[arg(long = "expect-candidate", value_name = "PINYIN=TEXT", value_parser = parse_content)]
    expect_candidates: Vec<(String, String)>,

    /// Treat warnings as failures
    #[arg(long)]
    strict: bool,

    /// Output format
    #[arg(long, value_enum, default_value_t = FormatArg::Text)]
    format: FormatArg,

    /// Wait limit for each RPC, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = 3000)]
    timeout_ms: u64,

    /// Voice: how long to wait after release for final or no_speech, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = 10000)]
    speech_timeout_ms: u64,

    /// Voice: how long to hold after pressing before release, in milliseconds (a real engine needs over a hundred milliseconds to open the microphone; too short records no audio)
    #[arg(long, value_name = "MS", default_value_t = 400)]
    speech_hold_ms: u64,

    /// Include the plain text of candidates and committed text in the output (by default only counts are given; recognition and input content do not go into the log)
    #[arg(long)]
    show_text: bool,
}

fn parse_content(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((p, t)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_alphabetic()) && !t.is_empty() => {
            Ok((p.to_ascii_lowercase(), t.to_string()))
        }
        _ => Err("write as pinyin=text; the pinyin may contain only letters".to_string()),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let options = Options {
        profile: match cli.profile {
            ProfileArg::Auto => Profile::Auto,
            ProfileArg::Declaration => Profile::Declaration,
            ProfileArg::Pinyin => Profile::Pinyin,
            ProfileArg::Speech => Profile::Speech,
            ProfileArg::Full => Profile::Full,
            ProfileArg::Postprocess => Profile::Postprocess,
        },
        timeout: Duration::from_millis(cli.timeout_ms),
        speech_timeout: Duration::from_millis(cli.speech_timeout_ms),
        speech_hold: Duration::from_millis(cli.speech_hold_ms),
        require: cli.require,
        expect_candidates: cli.expect_candidates,
        show_text: cli.show_text,
    };
    let channel = match connect(&cli.address).await {
        Ok(channel) => channel,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    let report = run(channel, &cli.address.to_string(), &options).await;
    match cli.format {
        FormatArg::Text => print!("{}", report.render_text()),
        FormatArg::Json => println!("{}", report.render_json()),
    }
    if report.passed(cli.strict) {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
