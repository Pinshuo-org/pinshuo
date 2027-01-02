//! Fake Gateway: the peer for the fcitx5 shell integration tests. A standalone process, a real tonic `ClientService` server, with a very small but stateful model.
//!
//! Usage: `pinshuo-fcitx5-fake-gateway --listen unix:/absolute/path | 127.0.0.1:port --log <call log file>`
//! After listening it writes one line `ready` to standard output. It exits on SIGTERM (default action).
//!
//! Model (one pinyin buffer per session):
//! - Letters are appended and COMPOSING is returned: preedit = buffer, always 7 candidates (你 泥 尼 拟 逆 呢 妮), 5 per page, snapshot number = number of buffer changes.
//! - Space commits the highlighted item; Down/Up move the highlight, PageDown/PageUp turn the page (highlight ±5); BackSpace deletes one, Esc cancels, Return commits the letters in the buffer.
//! - Digit selection uses `PinyinSelect` and commits the matching item on that page.
//! - Magic letters (to create asynchrony and slow responses for the shell tests): after `z`, 150 ms later `PinyinEvents` pushes composition_lost and clears the buffer;
//!   the reply to `q` is delayed 1200 ms (longer than the frontend's 700 ms deadline).
//! - Voice: `SpeechPress` returns PINYIN_COMPOSING when the buffer is not empty, otherwise pushes LISTENING via `SessionEvents` and a draft "你" 200 ms later;
//!   `SpeechRelease` pushes RECOGNIZING and the final result "你好"; `SpeechCancel` cancels.
//! - Each line of the call log is `<method> <session> [details]`: only the method name, session number, index, snapshot, virtual key code and frontend_id, nothing beyond candidate text.

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use pinshuo_proto::client as pb;
use pinshuo_proto::client::client_service_server::{ClientService, ClientServiceServer};
use tokio::sync::mpsc;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream, UnixListenerStream};
use tonic::{Request, Response, Status};

const CANDIDATES: [&str; 7] = ["你", "泥", "尼", "拟", "逆", "呢", "妮"];
const PAGE_SIZE: usize = 5;

const VK_BACK: u32 = 0x08;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_UP: u32 = 0x26;
const VK_DOWN: u32 = 0x28;

type Events<T> = (mpsc::UnboundedSender<T>, Option<mpsc::UnboundedReceiver<T>>);

struct Session {
    buffer: String,
    highlight: usize,
    snapshot: u64,
    speech: bool,
    session_events: Events<pb::SessionEvent>,
    session_seq: u64,
    pinyin_events: Events<pb::PinyinEvent>,
    pinyin_seq: u64,
}

struct Fake {
    next: AtomicU64,
    sessions: Mutex<HashMap<String, Session>>,
    log: Mutex<std::fs::File>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Svc(Arc<Fake>);

type R<T> = Result<Response<T>, Status>;

fn error(code: pb::ClientErrorCode) -> pb::ClientError {
    pb::ClientError {
        code: code as i32,
        message: String::new(),
    }
}

impl Fake {
    fn rec(&self, line: String) {
        let mut file = lock(&self.log);
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }

    fn page(highlight: usize, snapshot: u64) -> pb::CandidatePage {
        let start = highlight / PAGE_SIZE * PAGE_SIZE;
        let end = (start + PAGE_SIZE).min(CANDIDATES.len());
        pb::CandidatePage {
            snapshot,
            page_index: (highlight / PAGE_SIZE) as u32,
            page_count: CANDIDATES.len().div_ceil(PAGE_SIZE) as u32,
            page_size: PAGE_SIZE as u32,
            total: CANDIDATES.len() as u32,
            highlight_in_page: (highlight % PAGE_SIZE) as u32,
            texts: CANDIDATES[start..end]
                .iter()
                .map(|t| t.to_string())
                .collect(),
            ..Default::default()
        }
    }

    fn result(code: pb::PinyinOutcome, commit: &str, session: &Session) -> pb::PinyinResult {
        pb::PinyinResult {
            code: code as i32,
            commit_text: commit.to_string(),
            preedit: session.buffer.clone(),
            cursor: session.buffer.len() as u32,
            page: (!session.buffer.is_empty())
                .then(|| Self::page(session.highlight, session.snapshot)),
            composition_lost: false,
            commit_image: String::new(),
        }
    }

    fn push_session_event(&self, id: &str, event: pb::session_event::Event) {
        if let Some(s) = lock(&self.sessions).get_mut(id) {
            s.session_seq += 1;
            let _ = s.session_events.0.send(pb::SessionEvent {
                seq: s.session_seq,
                event: Some(event),
            });
        }
    }
}

macro_rules! unknown_session {
    ($outcome:path, $response:ident) => {
        return Ok(Response::new(pb::$response {
            outcome: Some($outcome(error(pb::ClientErrorCode::UnknownSession))),
        }))
    };
}

#[tonic::async_trait]
impl ClientService for Svc {
    async fn open_session(
        &self,
        request: Request<pb::OpenSessionRequest>,
    ) -> R<pb::OpenSessionResponse> {
        let id = format!("s{}", self.0.next.fetch_add(1, Ordering::SeqCst));
        let (stx, srx) = mpsc::unbounded_channel();
        let (ptx, prx) = mpsc::unbounded_channel();
        lock(&self.0.sessions).insert(
            id.clone(),
            Session {
                buffer: String::new(),
                highlight: 0,
                snapshot: 0,
                speech: false,
                session_events: (stx, Some(srx)),
                session_seq: 0,
                pinyin_events: (ptx, Some(prx)),
                pinyin_seq: 0,
            },
        );
        self.0.rec(format!(
            "OpenSession {id} frontend={}",
            request.into_inner().frontend_id
        ));
        Ok(Response::new(pb::OpenSessionResponse {
            outcome: Some(pb::open_session_response::Outcome::Result(
                pb::OpenSessionResult {
                    session_id: id,
                    protocol_version: 1,
                },
            )),
        }))
    }

    async fn close_session(
        &self,
        request: Request<pb::CloseSessionRequest>,
    ) -> R<pb::CloseSessionResponse> {
        let id = request.into_inner().session_id;
        lock(&self.0.sessions).remove(&id);
        self.0.rec(format!("CloseSession {id}"));
        Ok(Response::new(pb::CloseSessionResponse {
            outcome: Some(pb::close_session_response::Outcome::Result(())),
        }))
    }

    async fn get_capabilities(
        &self,
        _: Request<pb::GetCapabilitiesRequest>,
    ) -> R<pb::GetCapabilitiesResponse> {
        self.0.rec("GetCapabilities".to_string());
        let status = |capability: pb::Capability, state: pb::ServiceState| pb::CapabilityStatus {
            capability: capability as i32,
            state: state as i32,
            usable: state != pb::ServiceState::Unavailable,
            ..Default::default()
        };
        Ok(Response::new(pb::GetCapabilitiesResponse {
            capabilities: vec![
                status(pb::Capability::Pinyin, pb::ServiceState::Available),
                status(pb::Capability::Speech, pb::ServiceState::Degraded),
            ],
            ..Default::default()
        }))
    }

    type WatchStatusStream = ReceiverStream<Result<pb::StatusOverview, Status>>;
    async fn watch_status(&self, _: Request<pb::WatchStatusRequest>) -> R<Self::WatchStatusStream> {
        Err(Status::unimplemented("WatchStatus"))
    }

    async fn pinyin_key(&self, request: Request<pb::PinyinKeyRequest>) -> R<pb::PinyinKeyResponse> {
        use pb::pinyin_key_response::Outcome as O;
        use pb::PinyinOutcome as P;
        let req = request.into_inner();
        let vk = req.key.map(|k| k.virtual_key).unwrap_or(0);
        // Input context (decision 0022): only records whether a program identifier is present and the number of characters before the cursor, not the content. Without context the log is the same as before.
        let ctx = req
            .context
            .as_ref()
            .map(|c| format!(" ctx=app:{},before:{},kind:{}", !c.app_id.is_empty(), c.before_cursor.chars().count(), c.field_kind))
            .unwrap_or_default();
        self.0
            .rec(format!("PinyinKey {} vk={vk:#x}{ctx}", req.session_id));
        if vk == 'Q' as u32 {
            // Slow response: later than the frontend's 700 ms deadline.
            tokio::time::sleep(Duration::from_millis(1200)).await;
        }
        let (result, lost) = {
            let mut sessions = lock(&self.0.sessions);
            let Some(s) = sessions.get_mut(&req.session_id) else {
                unknown_session!(O::Error, PinyinKeyResponse)
            };
            if s.speech {
                return Ok(Response::new(pb::PinyinKeyResponse {
                    outcome: Some(O::Error(error(pb::ClientErrorCode::SpeechInProgress))),
                }));
            }
            let composing = !s.buffer.is_empty();
            let result = match vk {
                0x41..=0x5A => {
                    s.buffer.push((vk as u8 + 32) as char);
                    s.highlight = 0;
                    s.snapshot += 1;
                    Some((P::Composing, String::new()))
                }
                VK_SPACE if composing => {
                    let text = CANDIDATES[s.highlight].to_string();
                    s.buffer.clear();
                    s.highlight = 0;
                    Some((P::Committed, text))
                }
                VK_DOWN if composing => {
                    s.highlight = (s.highlight + 1).min(CANDIDATES.len() - 1);
                    s.snapshot += 1;
                    Some((P::Composing, String::new()))
                }
                VK_UP if composing => {
                    s.highlight = s.highlight.saturating_sub(1);
                    s.snapshot += 1;
                    Some((P::Composing, String::new()))
                }
                VK_NEXT if composing => {
                    s.highlight = (s.highlight + PAGE_SIZE).min(CANDIDATES.len() - 1);
                    s.snapshot += 1;
                    Some((P::Composing, String::new()))
                }
                VK_PRIOR if composing => {
                    s.highlight = s.highlight.saturating_sub(PAGE_SIZE);
                    s.snapshot += 1;
                    Some((P::Composing, String::new()))
                }
                VK_BACK if composing => {
                    s.buffer.pop();
                    s.highlight = 0;
                    s.snapshot += 1;
                    Some(if s.buffer.is_empty() {
                        (P::Cancelled, String::new())
                    } else {
                        (P::Composing, String::new())
                    })
                }
                VK_ESCAPE if composing => {
                    s.buffer.clear();
                    s.highlight = 0;
                    Some((P::Cancelled, String::new()))
                }
                VK_RETURN if composing => {
                    let text = std::mem::take(&mut s.buffer);
                    s.highlight = 0;
                    Some((P::Committed, text))
                }
                _ => None,
            };
            let lost = s.buffer == "z";
            let (code, commit) = result.unwrap_or((P::Unhandled, String::new()));
            (Fake::result(code, &commit, s), lost)
        };
        if lost {
            let (me, id) = (self.0.clone(), req.session_id.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                let mut sessions = lock(&me.sessions);
                if let Some(s) = sessions.get_mut(&id) {
                    s.buffer.clear();
                    s.pinyin_seq += 1;
                    let _ = s.pinyin_events.0.send(pb::PinyinEvent {
                        seq: s.pinyin_seq,
                        event: Some(pb::pinyin_event::Event::CompositionLost(error(
                            pb::ClientErrorCode::Unspecified,
                        ))),
                    });
                    drop(sessions);
                    me.rec(format!("EventPush {id} composition_lost"));
                }
            });
        }
        Ok(Response::new(pb::PinyinKeyResponse {
            outcome: Some(O::Result(result)),
        }))
    }

    async fn pinyin_page(&self, _: Request<pb::PinyinPageRequest>) -> R<pb::PinyinPageResponse> {
        Err(Status::unimplemented("PinyinPage"))
    }

    async fn pinyin_select(
        &self,
        request: Request<pb::PinyinSelectRequest>,
    ) -> R<pb::PinyinSelectResponse> {
        use pb::pinyin_select_response::Outcome as O;
        let req = request.into_inner();
        self.0.rec(format!(
            "PinyinSelect {} idx={} snap={}",
            req.session_id, req.index_in_page, req.snapshot
        ));
        let mut sessions = lock(&self.0.sessions);
        let Some(s) = sessions.get_mut(&req.session_id) else {
            unknown_session!(O::Error, PinyinSelectResponse)
        };
        let start = s.highlight / PAGE_SIZE * PAGE_SIZE;
        let text = CANDIDATES
            .get(start + req.index_in_page as usize)
            .copied()
            .unwrap_or("");
        s.buffer.clear();
        s.highlight = 0;
        Ok(Response::new(pb::PinyinSelectResponse {
            outcome: Some(O::Result(Fake::result(
                pb::PinyinOutcome::Committed,
                text,
                s,
            ))),
        }))
    }

    async fn pinyin_reset(
        &self,
        request: Request<pb::PinyinResetRequest>,
    ) -> R<pb::PinyinResetResponse> {
        let req = request.into_inner();
        let id = req.session_id;
        // The retract flag is only written when set, so the lines older scenarios match on stay as they were (decision 0071 scenarios look for it).
        let retract = if req.retract_last_commit { " retract=1" } else { "" };
        self.0.rec(format!("PinyinReset {id}{retract}"));
        if let Some(s) = lock(&self.0.sessions).get_mut(&id) {
            s.buffer.clear();
            s.highlight = 0;
        }
        Ok(Response::new(pb::PinyinResetResponse {
            outcome: Some(pb::pinyin_reset_response::Outcome::Result(())),
        }))
    }




    async fn speech_press(
        &self,
        request: Request<pb::SpeechPressRequest>,
    ) -> R<pb::SpeechPressResponse> {
        use pb::speech_press_response::Outcome as O;
        let request = request.into_inner();
        let continuous = request.continuous;
        let id = request.session_id;
        self.0.rec(format!("SpeechPress {id}"));
        {
            let mut sessions = lock(&self.0.sessions);
            let Some(s) = sessions.get_mut(&id) else {
                unknown_session!(O::Error, SpeechPressResponse)
            };
            if !s.buffer.is_empty() {
                return Ok(Response::new(pb::SpeechPressResponse {
                    outcome: Some(O::Error(error(pb::ClientErrorCode::PinyinComposing))),
                }));
            }
            s.speech = true;
        }
        self.0.push_session_event(
            &id,
            pb::session_event::Event::SpeechPhase(pb::SpeechPhase::Listening as i32),
        );
        let me = self.0.clone();
        let draft_id = id.clone();
        tokio::spawn(async move {
            // The draft arrives 200 ms after the press: later than the frontend's 150 ms "tap does not flash" timer.
            tokio::time::sleep(Duration::from_millis(200)).await;
            me.push_session_event(
                &draft_id,
                pb::session_event::Event::Draft(pb::SpeechDraft { text: "你".into() }),
            );
            // Continuous recording (decision 0078): a first sentence arrives while it is still going on.
            if continuous {
                tokio::time::sleep(Duration::from_millis(100)).await;
                me.push_session_event(
                    &draft_id,
                    pb::session_event::Event::FinalResult(pb::SpeechFinal {
                        decision_seq: 0,
                        text: "你好".into(),
                        translation: 0,
                    }),
                );
            }
        });
        Ok(Response::new(pb::SpeechPressResponse {
            outcome: Some(O::Result(())),
        }))
    }

    async fn speech_release(
        &self,
        request: Request<pb::SpeechReleaseRequest>,
    ) -> R<pb::SpeechReleaseResponse> {
        use pb::speech_release_response::Outcome as O;
        let id = request.into_inner().session_id;
        self.0.rec(format!("SpeechRelease {id}"));
        if let Some(s) = lock(&self.0.sessions).get_mut(&id) {
            s.speech = false;
        }
        self.0.push_session_event(
            &id,
            pb::session_event::Event::SpeechPhase(pb::SpeechPhase::Recognizing as i32),
        );
        self.0.push_session_event(
            &id,
            pb::session_event::Event::FinalResult(pb::SpeechFinal {
                decision_seq: 0,
                text: "你好".into(),
                translation: 0,
            }),
        );
        // The voice segment ends here (the real Gateway pushes ENDED after the final result): only then can pinyin continue using this session.
        self.0.push_session_event(
            &id,
            pb::session_event::Event::SpeechPhase(pb::SpeechPhase::Ended as i32),
        );
        Ok(Response::new(pb::SpeechReleaseResponse {
            outcome: Some(O::Result(())),
        }))
    }

    async fn speech_client_result(
        &self,
        _: Request<pb::SpeechClientResultRequest>,
    ) -> R<pb::SpeechClientResultResponse> {
        Err(Status::unimplemented("SpeechClientResult"))
    }
    async fn speech_audio_upload(
        &self,
        _request: tonic::Request<tonic::Streaming<pb::SpeechAudioUploadRequest>>,
    ) -> Result<tonic::Response<pb::SpeechAudioUploadResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("SpeechAudioUpload"))
    }

    async fn speech_cancel(
        &self,
        request: Request<pb::SpeechCancelRequest>,
    ) -> R<pb::SpeechCancelResponse> {
        let id = request.into_inner().session_id;
        self.0.rec(format!("SpeechCancel {id}"));
        if let Some(s) = lock(&self.0.sessions).get_mut(&id) {
            s.speech = false;
        }
        Ok(Response::new(pb::SpeechCancelResponse {
            outcome: Some(pb::speech_cancel_response::Outcome::Result(())),
        }))
    }

    async fn speech_choose(
        &self,
        _: Request<pb::SpeechChooseRequest>,
    ) -> R<pb::SpeechChooseResponse> {
        Err(Status::unimplemented("SpeechChoose"))
    }

    async fn speech_reopen_choice(
        &self,
        _: Request<pb::SpeechReopenChoiceRequest>,
    ) -> R<pb::SpeechReopenChoiceResponse> {
        Err(Status::unimplemented("SpeechReopenChoice"))
    }

    // Recorded by kind only (decision 0071): the pinyin scenarios check that a settled commit is reported once.
    async fn speech_outcome(&self, request: Request<pb::SpeechOutcomeRequest>) -> R<pb::SpeechOutcomeResponse> {
        let req = request.into_inner();
        self.0.rec(format!("SpeechOutcome {} kind={}", req.session_id, req.kind));
        Ok(Response::new(pb::SpeechOutcomeResponse {
            outcome: Some(pb::speech_outcome_response::Outcome::Result(())),
        }))
    }

    type SessionEventsStream = ReceiverStream<Result<pb::SessionEvent, Status>>;
    async fn session_events(
        &self,
        request: Request<pb::SessionEventsRequest>,
    ) -> R<Self::SessionEventsStream> {
        let id = request.into_inner().session_id;
        self.0.rec(format!("SessionEvents {id}"));
        let receiver = lock(&self.0.sessions)
            .get_mut(&id)
            .and_then(|s| s.session_events.1.take());
        let Some(receiver) = receiver else {
            return Err(Status::not_found("no such session"));
        };
        // The real Gateway pushes the full capability state first when the stream opens; the frontend treats the first event as "stream ready" (gives up if none arrives within 500 ms).
        self.0.push_session_event(
            &id,
            pb::session_event::Event::Status(pb::CapabilityStatus {
                capability: pb::Capability::Speech as i32,
                state: pb::ServiceState::Available as i32,
                usable: true,
                ..Default::default()
            }),
        );
        Ok(forward(receiver))
    }

    type PinyinEventsStream = ReceiverStream<Result<pb::PinyinEvent, Status>>;
    async fn pinyin_events(
        &self,
        request: Request<pb::PinyinEventsRequest>,
    ) -> R<Self::PinyinEventsStream> {
        let id = request.into_inner().session_id;
        self.0.rec(format!("PinyinEvents {id}"));
        let receiver = lock(&self.0.sessions)
            .get_mut(&id)
            .and_then(|s| s.pinyin_events.1.take());
        let Some(receiver) = receiver else {
            return Err(Status::not_found("no such session"));
        };
        Ok(forward(receiver))
    }
}

fn forward<T: Send + 'static>(
    mut receiver: mpsc::UnboundedReceiver<T>,
) -> Response<ReceiverStream<Result<T, Status>>> {
    let (tx, out) = mpsc::channel(16);
    tokio::spawn(async move {
        while let Some(event) = receiver.recv().await {
            if tx.send(Ok(event)).await.is_err() {
                break;
            }
        }
    });
    Response::new(ReceiverStream::new(out))
}

fn usage() -> ! {
    eprintln!(
        "usage: pinshuo-fcitx5-fake-gateway --listen unix:/abs/path|127.0.0.1:port --log <file>"
    );
    std::process::exit(2)
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut listen, mut log_path) = (None, None);
    let mut i = 0;
    while i + 1 < args.len() {
        match args[i].as_str() {
            "--listen" => listen = Some(args[i + 1].clone()),
            "--log" => log_path = Some(args[i + 1].clone()),
            _ => usage(),
        }
        i += 2;
    }
    let (Some(listen), Some(log_path)) = (listen, log_path) else {
        usage()
    };
    let log = std::fs::File::create(&log_path).expect("cannot create the log file");
    let fake = Arc::new(Fake {
        next: AtomicU64::new(1),
        sessions: Mutex::new(HashMap::new()),
        log: Mutex::new(log),
    });
    let service = ClientServiceServer::new(Svc(fake));
    let server = tonic::transport::Server::builder().add_service(service);
    if let Some(path) = listen.strip_prefix("unix:") {
        let _ = std::fs::remove_file(path);
        let listener = tokio::net::UnixListener::bind(path).expect("cannot bind the unix socket");
        println!("ready");
        let _ = std::io::stdout().flush();
        server
            .serve_with_incoming(UnixListenerStream::new(listener))
            .await
            .expect("server failed");
    } else if listen.starts_with("127.0.0.1:") {
        let listener = tokio::net::TcpListener::bind(&listen)
            .await
            .expect("cannot bind the tcp port");
        println!("ready");
        let _ = std::io::stdout().flush();
        server
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .expect("server failed");
    } else {
        usage();
    }
}
