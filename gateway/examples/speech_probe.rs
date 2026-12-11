//! 语音探针:对运行中的 Gateway 做一段语音(按住、松开、等结果),把事件打印出来。
//!
//! ```text
//! cargo run -p pinshuo-gateway --example speech_probe -- --addr unix:/run/user/1000/pinshuo/gateway.sock \
//!     --hold-ms 3000 --choose 1
//! ```
//!
//! 用于在真机上端到端检查多引擎语音:每路的状态、选择卡、自动选择或指定确认某一项。
//! 识别文字会打印出来,所以只对合成的测试语音使用。退出码:0 收到 ENDED;1 失败;2 参数无效。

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
    /// Gateway 地址:unix:/绝对路径
    #[arg(long)]
    addr: String,
    /// 按住多久(毫秒)再松开
    #[arg(long, default_value_t = 3000)]
    hold_ms: u64,
    /// 出现选择卡后立即确认这一项(从 0 起);不给则等倒计时自动选择
    #[arg(long)]
    choose: Option<u32>,
    /// 出现选择卡后先把高亮移到这一项,再等倒计时(验证 MOVE 停止倒计时)
    #[arg(long)]
    move_to: Option<u32>,
    /// 不做语音,改测拼音:依次按这些字母(例如 nihao),打印预编辑和第一页候选,再选第一个候选并打印上屏文字
    #[arg(long)]
    pinyin: Option<String>,
    /// 整段的等待上限(毫秒)
    #[arg(long, default_value_t = 30000)]
    timeout_ms: u64,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let Some(path) = cli.addr.strip_prefix("unix:") else {
        eprintln!("--addr 只支持 unix:/绝对路径");
        return std::process::ExitCode::from(2);
    };
    match run(&cli, PathBuf::from(path)).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("失败:{message}");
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
        .map_err(|e| format!("连接 Gateway:{e}"))?;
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
        .speech_press(SpeechPressRequest {
            session_id: session_id.clone(),
            speech_engines: Vec::new(),
        })
        .await
        .map_err(|e| e.to_string())?;
    println!("{} 按下", stamp());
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
            println!("{} 松开", stamp());
            released = true;
        }
        let wait = if released {
            deadline
        } else {
            release_at.min(deadline)
        };
        let message = match tokio::time::timeout_at(wait, events.message()).await {
            Err(_) if tokio::time::Instant::now() >= deadline => return Err("等待超时".into()),
            Err(_) => continue,
            Ok(message) => message
                .map_err(|e| e.to_string())?
                .ok_or("事件流提前结束")?,
        };
        match message.event {
            Some(session_event::Event::SpeechPhase(phase)) => {
                let phase = SpeechPhase::try_from(phase).unwrap_or(SpeechPhase::Unspecified);
                println!("{} 阶段 {phase:?}", stamp());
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
                    println!("{} 通道 {line}", stamp());
                    last_lanes = line;
                }
            }
            Some(session_event::Event::SpeechChoice(choice)) => {
                println!(
                    "{} 选择卡 #{} 高亮 {} 自动 {} 倒计时 {}/{}ms 不同处 {}",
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
                        })
                        .await
                        .map_err(|e| e.to_string())?;
                    println!("{} 移动高亮到 {index}", stamp());
                } else if let (Some(index), false) = (cli.choose, confirmed) {
                    confirmed = true;
                    client
                        .speech_choose(SpeechChooseRequest {
                            session_id: session_id.clone(),
                            choice_id: choice.choice_id,
                            action: ChooseAction::Confirm as i32,
                            index,
                            engine_id: String::new(),
                        })
                        .await
                        .map_err(|e| e.to_string())?;
                    println!("{} 确认 {index}", stamp());
                }
            }
            Some(session_event::Event::Draft(draft)) => {
                println!("{} 草稿 “{}”", stamp(), draft.text)
            }
            Some(session_event::Event::FinalResult(fin)) => {
                println!("{} 最终 “{}”", stamp(), fin.text)
            }
            Some(session_event::Event::NoSpeech(_)) => println!("{} 无语音", stamp()),
            Some(session_event::Event::SpeechError(error)) => {
                println!("{} 错误 {:?} {}", stamp(), error.code(), error.message)
            }
            Some(session_event::Event::Status(status)) => {
                println!(
                    "{} 能力 {:?} usable={} {}",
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

/// 拼音探针:按字母,打印预编辑和第一页候选,选第一个候选。
async fn pinyin(
    client: &mut ClientServiceClient<tonic::transport::Channel>,
    session_id: &str,
    letters: &str,
) -> Result<(), String> {
    // 拼音事件流(与语音的 SessionEvents 分开):候选在后台读深整合后,更新从这里推来。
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
            "快照 {} 共 {} 项 {} 页  第 1 页 [{}]  路 [{}]",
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
                println!("按 {letter} ({:>4}ms)  预编辑 {:?}  {detail}", sent.elapsed().as_millis(), result.preedit);
            }
            other => return Err(format!("PinyinKey:{other:?}")),
        }
    }
    // 停下来:等后台读深。最后一次按键之后的更新才是读深的结果。
    let wait = tokio::time::Instant::now() + Duration::from_millis(3000);
    loop {
        match tokio::time::timeout_at(wait, events.message()).await {
            Err(_) => break,
            Ok(Err(e)) => return Err(e.to_string()),
            Ok(Ok(None)) => break,
            Ok(Ok(Some(event))) => match event.event {
                Some(pinyin_event::Event::CandidatesUpdated(update)) => {
                    let detail = update.page.as_ref().map(|p| describe(p)).unwrap_or_default();
                    println!("{:>6}ms 事件 候选更新  {detail}", start.elapsed().as_millis());
                }
                Some(pinyin_event::Event::CompositionLost(_)) => println!("事件 组合丢失"),
                other => println!("事件 {other:?}"),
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
                "选第 1 个 -> {:?} 上屏 {:?} 余下预编辑 {:?}",
                result.code(),
                result.commit_text,
                result.preedit
            );
            Ok(())
        }
        other => Err(format!("PinyinSelect:{other:?}")),
    }
}
