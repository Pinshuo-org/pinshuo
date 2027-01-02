//! Speech probe: performs one speech input against a running Gateway (press, release, wait for the result) and prints the events.
//!
//! ```text
//! cargo run -p pinshuo-gateway --example speech_probe -- --addr unix:/run/user/1000/pinshuo/gateway.sock \
//!     --hold-ms 3000 --choose 1
//! ```
//!
//! Used to check multi-engine speech end to end on real hardware: the status of each path, the choice card, and automatic selection or confirming a specific item.
//! Recognized text is printed, so use it only with synthetic test speech. Exit codes: 0 ENDED received; 1 failure; 2 invalid arguments.

use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use hyper_util::rt::TokioIo;
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    open_session_response, pinyin_key_response, pinyin_select_response, session_event,
    ChooseAction, KeyEvent, OpenSessionRequest, PinyinKeyRequest, PinyinSelectRequest,
    pinyin_event, PinyinEventsRequest, SessionEventsRequest, SpeechChooseRequest, SpeechPhase, SpeechPressRequest,
    SpeechReleaseRequest,
};
use tokio::net::UnixStream;
use tonic::transport::{Endpoint, Uri};
use tower::service_fn;

#[derive(Debug, Parser)]
struct Cli {
    /// Gateway address: unix:/absolute/path
    #[arg(long)]
    addr: String,
    /// How long to hold the key before releasing (milliseconds)
    #[arg(long, default_value_t = 3000)]
    hold_ms: u64,
    /// Continuous recording (decision 0078): `--hold-ms` is then the time until recording is ended; every sentence gets its own final result
    #[arg(long)]
    continuous: bool,
    /// Confirm this item right after the choice card appears (0-based); if not given, wait for the countdown to auto-select
    #[arg(long)]
    choose: Option<u32>,
    /// After the choice card appears, first move the highlight to this item, then wait for the countdown (verifies that MOVE stops the countdown)
    #[arg(long)]
    move_to: Option<u32>,
    /// No speech; test pinyin instead: press these letters in turn (e.g. nihao), print the preedit and the first page of candidates, then select the first candidate and print the committed text
    #[arg(long)]
    pinyin: Option<String>,
    /// Upper bound for waiting on the whole run (milliseconds)
    #[arg(long, default_value_t = 30000)]
    timeout_ms: u64,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let Some(path) = cli.addr.strip_prefix("unix:") else {
        eprintln!("--addr only supports unix:/absolute/path");
        return std::process::ExitCode::from(2);
    };
    match run(&cli, PathBuf::from(path)).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("failed: {message}");
            std::process::ExitCode::from(1)
        }
    }
}

async fn run(cli: &Cli, path: PathBuf) -> Result<(), String> {
    let channel = Endpoint::try_from("http://[::]:50051")
        .map_err(|e| e.to_string())?
        .connect_with_connector(service_fn(move |_: Uri| {
            let path = path.clone();
            async move { UnixStream::connect(path).await.map(TokioIo::new) }
        }))
        .await
        .map_err(|e| format!("connect to Gateway: {e}"))?;
    let mut client = ClientServiceClient::new(channel);

    let opened = client
        .open_session(OpenSessionRequest {
            frontend_id: "speech-probe".into(),
        })
        .await
        .map_err(|e| e.to_string())?
        .into_inner();
    let session_id = match opened.outcome {
        Some(open_session_response::Outcome::Result(r)) => r.session_id,
        other => return Err(format!("OpenSession:{other:?}")),
    };
    if let Some(letters) = &cli.pinyin {
        return pinyin(&mut client, &session_id, letters).await;
    }
    let mut events = client
        .session_events(SessionEventsRequest {
            session_id: session_id.clone(),
        })
        .await
        .map_err(|e| e.to_string())?
        .into_inner();

    let start = std::time::Instant::now();
    let stamp = move || format!("{:>6}ms", start.elapsed().as_millis());

    client
        .speech_press(SpeechPressRequest { client_engines: Vec::new(),
            session_id: session_id.clone(),
            speech_engines: Vec::new(),
            field_kind: 0,
            translate: String::new(),
            continuous: cli.continuous,
            client_audio: false,
        })
        .await
        .map_err(|e| e.to_string())?;
    println!("{} press", stamp());
    let release_at = tokio::time::Instant::now() + Duration::from_millis(cli.hold_ms);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(cli.timeout_ms);
    let mut released = false;
    let mut moved = false;
    let mut confirmed = false;
    let mut last_lanes = String::new();

    loop {
        if !released && tokio::time::Instant::now() >= release_at {
            client
                .speech_release(SpeechReleaseRequest {
                    session_id: session_id.clone(),
                })
                .await
                .map_err(|e| e.to_string())?;
            println!("{} release", stamp());
            released = true;
        }
        let wait = if released {
            deadline
        } else {
            release_at.min(deadline)
        };
        let message = match tokio::time::timeout_at(wait, events.message()).await {
            Err(_) if tokio::time::Instant::now() >= deadline => return Err("wait timed out".into()),
            Err(_) => continue,
            Ok(message) => message
                .map_err(|e| e.to_string())?
                .ok_or("event stream ended early")?,
        };
        match message.event {
            Some(session_event::Event::SpeechPhase(phase)) => {
                let phase = SpeechPhase::try_from(phase).unwrap_or(SpeechPhase::Unspecified);
                println!("{} phase {phase:?}", stamp());
                if phase == SpeechPhase::Ended {
                    return Ok(());
                }
            }
            Some(session_event::Event::SpeechLanes(lanes)) => {
                let line = lanes
                    .lanes
                    .iter()
                    .map(|l| {
                        format!(
                            "{}[{:?}]“{}”",
                            l.engine_id,
                            pinshuo_proto::client::LaneState::try_from(l.state).unwrap_or_default(),
                            l.text
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("  ");
                if line != last_lanes {
                    println!("{} channel {line}", stamp());
                    last_lanes = line;
                }
            }
            Some(session_event::Event::SpeechChoice(choice)) => {
                println!(
                    "{} choice card #{} highlight {} auto {} countdown {}/{}ms differs {}",
                    stamp(),
                    choice.choice_id,
                    choice.highlight,
                    choice.auto_index,
                    choice.countdown_ms,
                    choice.countdown_total_ms,
                    choice.differences
                );
                for (i, item) in choice.items.iter().enumerate() {
                    println!("         {}. {:?} “{}”", i, item.engine_ids, item.text);
                }
                if let (Some(index), false) = (cli.move_to, moved) {
                    moved = true;
                    client
                        .speech_choose(SpeechChooseRequest {
                            session_id: session_id.clone(),
                            choice_id: choice.choice_id,
                            action: ChooseAction::Move as i32,
                            index,
                            engine_id: String::new(),
                            text: String::new(),
                            translate: None,
                            forks: Vec::new(),
                        })
                        .await
                        .map_err(|e| e.to_string())?;
                    println!("{} move highlight to {index}", stamp());
                } else if let (Some(index), false) = (cli.choose, confirmed) {
                    confirmed = true;
                    client
                        .speech_choose(SpeechChooseRequest {
                            session_id: session_id.clone(),
                            choice_id: choice.choice_id,
                            action: ChooseAction::Confirm as i32,
                            index,
                            engine_id: String::new(),
                            text: String::new(),
                            translate: None,
                            forks: Vec::new(),
                        })
                        .await
                        .map_err(|e| e.to_string())?;
                    println!("{} confirm {index}", stamp());
                }
            }
            Some(session_event::Event::Draft(draft)) => {
                println!("{} draft “{}”", stamp(), draft.text)
            }
            Some(session_event::Event::FinalResult(fin)) => {
                println!("{} final “{}”", stamp(), fin.text)
            }
            Some(session_event::Event::Dictation(d)) => {
                println!("{} dictation hearing={} pending={} lost={} stopping={}", stamp(), d.hearing, d.pending, d.lost, d.stopping)
            }
            Some(session_event::Event::NoSpeech(_)) => println!("{} no speech", stamp()),
            Some(session_event::Event::SpeechError(error)) => {
                println!("{} error {:?} {}", stamp(), error.code(), error.message)
            }
            Some(session_event::Event::Status(status)) => {
                println!(
                    "{} capability {:?} usable={} {}",
                    stamp(),
                    status.capability(),
                    status.usable,
                    status.detail
                )
            }
            _ => {}
        }
    }
}

/// Pinyin probe: presses letters, prints the preedit and the first page of candidates, then selects the first candidate.
async fn pinyin(
    client: &mut ClientServiceClient<tonic::transport::Channel>,
    session_id: &str,
    letters: &str,
) -> Result<(), String> {
    // Pinyin event stream (separate from the speech SessionEvents): after the background deep read is merged, updates are pushed from here.
    let mut events = client
        .pinyin_events(PinyinEventsRequest {
            session_id: session_id.to_string(),
        })
        .await
        .map_err(|e| e.to_string())?
        .into_inner();
    let start = std::time::Instant::now();
    let describe = |page: &pinshuo_proto::client::CandidatePage| {
        let lanes: Vec<String> = page.lanes.iter().map(|l| format!("{}:{:?}", l.engine_id, l.state())).collect();
        format!(
            "snapshot {} total {} items {} pages  page 1 [{}]  paths [{}]",
            page.snapshot,
            page.total,
            page.page_count,
            page.texts.join(" "),
            lanes.join(" ")
        )
    };
    for letter in letters.chars() {
        let sent = std::time::Instant::now();
        let response = client
            .pinyin_key(PinyinKeyRequest {
                session_id: session_id.to_string(),
                key: Some(KeyEvent {
                    virtual_key: letter.to_ascii_uppercase() as u32,
                    modifiers: None,
                }),
                ..Default::default()
            })
            .await
            .map_err(|e| e.to_string())?
            .into_inner();
        match response.outcome {
            Some(pinyin_key_response::Outcome::Result(result)) => {
                let detail = result.page.as_ref().map(|p| describe(p)).unwrap_or_default();
                println!("key {letter} ({:>4}ms)  preedit {:?}  {detail}", sent.elapsed().as_millis(), result.preedit);
            }
            other => return Err(format!("PinyinKey:{other:?}")),
        }
    }
    // Stop and wait for the background deep read. Only the update after the last key press is the deep-read result.
    let wait = tokio::time::Instant::now() + Duration::from_millis(3000);
    loop {
        match tokio::time::timeout_at(wait, events.message()).await {
            Err(_) => break,
            Ok(Err(e)) => return Err(e.to_string()),
            Ok(Ok(None)) => break,
            Ok(Ok(Some(event))) => match event.event {
                Some(pinyin_event::Event::CandidatesUpdated(update)) => {
                    let detail = update.page.as_ref().map(|p| describe(p)).unwrap_or_default();
                    println!("{:>6}ms event candidate update  {detail}", start.elapsed().as_millis());
                }
                Some(pinyin_event::Event::CompositionLost(_)) => println!("event composition lost"),
                other => println!("event {other:?}"),
            },
        }
    }
    let response = client
        .pinyin_select(PinyinSelectRequest {
            session_id: session_id.to_string(),
            index_in_page: 0,
            snapshot: 0,
        })
        .await
        .map_err(|e| e.to_string())?
        .into_inner();
    match response.outcome {
        Some(pinyin_select_response::Outcome::Result(result)) => {
            println!(
                "select 1st -> {:?} commit {:?} remaining preedit {:?}",
                result.code(),
                result.commit_text,
                result.preedit
            );
            Ok(())
        }
        other => Err(format!("PinyinSelect:{other:?}")),
    }
}
