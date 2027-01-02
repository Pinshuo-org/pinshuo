//! gRPC calls for pinyin and voice, and the two server event streams. Corresponds to the C++ `pinyin-client.*`.
//!
//! Covers `OpenSession`, `CloseSession`, `PinyinKey`, `PinyinSelect`, `PinyinReset`, `SpeechPress`,
//! `SpeechRelease`, `SpeechCancel`, `SpeechChoose` of `client.proto`. Paging does not call `PinyinPage`: PgUp and PgDn are sent as
//! `PinyinKey` (0x21, 0x22) through the Gateway's key path.
//!
//! Every call has a deadline (a timeout returns a `Transport` failure). This is the guarantee that the main thread never hangs: the framework's event loop waits at most one timeout length.
//!
//! The method's error value is [`CallResult`]: `kind` is only ever `Transport` or `Business` (success returns `Ok`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use pinshuo_proto::client as pb;
use pinshuo_proto::client::{
    ChooseAction, ClientErrorCode, PinyinLaneState, PinyinOutcome, PreferredReason,
};
use tokio::sync::Notify;
use tonic::Status;

use crate::connection::{call_with_deadline, runtime, Connection};
use crate::types::{CallKind, CallResult, CandidatePageView, Lane, PinyinReply};

/// Default timeout for pinyin and ordinary calls (the adapter chooses per framework; fcitx5 uses 700 ms).
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_millis(700);
/// Default timeout for voice calls.
pub const DEFAULT_SPEECH_TIMEOUT: Duration = Duration::from_millis(1500);
/// Default timeout for selection calls (at least the ordinary call timeout). Selection is the only call that commits text: once the Gateway has chosen and the backend has committed,
/// if the frontend gives up because it waited too long, the committed text is lost and the key would also leak to the application. When much pinyin remains, one selection takes several hundred milliseconds in the backend,
/// so the timeout is wider than the ordinary call's.
pub const DEFAULT_SELECT_TIMEOUT: Duration = Duration::from_millis(2500);

fn transport_failure(method: &str, status: &Status) -> CallResult {
    CallResult {
        kind: CallKind::Transport,
        error_code: ClientErrorCode::Unspecified,
        detail: format!("{method} failed with gRPC status {}", status.code() as i32),
    }
}

fn business_failure(method: &str, error: &pb::ClientError) -> CallResult {
    CallResult {
        kind: CallKind::Business,
        error_code: ClientErrorCode::try_from(error.code).unwrap_or(ClientErrorCode::Unspecified),
        detail: format!("{method} refused with ClientError code {}", error.code),
    }
}

fn no_outcome(method: &str) -> CallResult {
    CallResult {
        kind: CallKind::Transport,
        error_code: ClientErrorCode::Unspecified,
        detail: format!("{method} returned no outcome"),
    }
}

/// Converts the `CandidatePage` in the protocol into a frontend copy (shared by pinyin results and `PinyinEvents` updates).
/// `sources` is valid only if its length equals `texts`; a length mismatch is treated as absent.
pub fn candidate_page_view(page: &pb::CandidatePage) -> CandidatePageView {
    let sources = if page.sources.len() == page.texts.len() {
        page.sources
            .iter()
            .map(|one| one.engine_ids.clone())
            .collect()
    } else {
        Vec::new()
    };
    CandidatePageView {
        snapshot: page.snapshot,
        page_index: page.page_index,
        page_count: page.page_count,
        page_size: page.page_size,
        total: page.total,
        texts: page.texts.clone(),
        highlight_in_page: page.highlight_in_page,
        sources,
        lanes: page
            .lanes
            .iter()
            .map(|lane| Lane {
                engine_id: lane.engine_id.clone(),
                active: lane.state == PinyinLaneState::Active as i32,
            })
            .collect(),
        preferred: PreferredReason::try_from(page.preferred)
            .unwrap_or(PreferredReason::Unspecified),
        picture_ids: page.picture_ids.clone(),
    }
}

fn reply_of(result: &pb::PinyinResult) -> PinyinReply {
    PinyinReply {
        outcome: PinyinOutcome::try_from(result.code).unwrap_or(PinyinOutcome::Unspecified),
        commit_text: result.commit_text.clone(),
        commit_image: result.commit_image.clone(),
        preedit: result.preedit.clone(),
        cursor: result.cursor,
        has_page: result.page.is_some(),
        page: result
            .page
            .as_ref()
            .map(candidate_page_view)
            .unwrap_or_default(),
        composition_lost: result.composition_lost,
    }
}

pub struct Client {
    connection: Connection,
    timeout: Duration,
    speech_timeout: Duration,
    select_timeout: Duration,
    frontend_id: String,
}

impl Client {
    /// `frontend_id` is written into `OpenSession` (used only for logs and status display), e.g. `"fcitx5"`, `"ibus"`.
    pub fn new(connection: Connection, timeout: Duration, frontend_id: &str) -> Self {
        Self {
            connection,
            timeout,
            speech_timeout: DEFAULT_SPEECH_TIMEOUT,
            select_timeout: DEFAULT_SELECT_TIMEOUT.max(timeout),
            frontend_id: frontend_id.to_string(),
        }
    }

    pub fn with_speech_timeout(mut self, speech_timeout: Duration) -> Self {
        self.speech_timeout = speech_timeout;
        self
    }

    pub fn with_select_timeout(mut self, select_timeout: Duration) -> Self {
        self.select_timeout = select_timeout;
        self
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// On success, returns the session id.
    pub fn open_session(&self) -> Result<String, CallResult> {
        let request = tonic::Request::new(pb::OpenSessionRequest {
            frontend_id: self.frontend_id.clone(),
        });
        let response =
            call_with_deadline(self.timeout, self.connection.stub().open_session(request))
                .map_err(|s| transport_failure("OpenSession", &s))?;
        match response.outcome {
            Some(pb::open_session_response::Outcome::Error(e)) => {
                Err(business_failure("OpenSession", &e))
            }
            Some(pb::open_session_response::Outcome::Result(r)) => Ok(r.session_id),
            None => Err(no_outcome("OpenSession")),
        }
    }

    pub fn close_session(&self, session_id: &str) -> Result<(), CallResult> {
        let request = tonic::Request::new(pb::CloseSessionRequest {
            session_id: session_id.to_string(),
        });
        let response =
            call_with_deadline(self.timeout, self.connection.stub().close_session(request))
                .map_err(|s| transport_failure("CloseSession", &s))?;
        match response.outcome {
            Some(pb::close_session_response::Outcome::Error(e)) => {
                Err(business_failure("CloseSession", &e))
            }
            _ => Ok(()),
        }
    }

    pub fn pinyin_key(
        &self,
        session_id: &str,
        virtual_key: u32,
    ) -> Result<PinyinReply, CallResult> {
        self.pinyin_key_with_context(session_id, virtual_key, None)
    }

    /// A key press with an input context (decision 0022 / ADR 0022). `context` is given only with the first key press of a composition.
    pub fn pinyin_key_with_context(
        &self,
        session_id: &str,
        virtual_key: u32,
        context: Option<pb::InputContext>,
    ) -> Result<PinyinReply, CallResult> {
        self.pinyin_key_event(session_id, virtual_key, false, context)
    }

    /// A key press with optional Shift modifier and input context (used for picture-prefix triggers like `#`, `@`, `~`; ADR 0067).
    pub fn pinyin_key_event(
        &self,
        session_id: &str,
        virtual_key: u32,
        shift: bool,
        context: Option<pb::InputContext>,
    ) -> Result<PinyinReply, CallResult> {
        let modifiers = shift.then_some(pb::Modifiers {
            shift: true,
            control: false,
            alt: false,
            meta: false,
        });
        let message = pb::PinyinKeyRequest {
            session_id: session_id.to_string(),
            key: Some(pb::KeyEvent {
                virtual_key,
                modifiers,
            }),
            context,
            // Takes effect on the first key press of each composition; if the setting panel changes the switch, the next composition uses the new one.
            pinyin_engines: crate::pinyin_engines::read_pinyin_engine_preference(),
        };
        let response = call_with_deadline(
            self.timeout,
            self.connection
                .stub()
                .pinyin_key(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("PinyinKey", &s))?;
        match response.outcome {
            Some(pb::pinyin_key_response::Outcome::Error(e)) => {
                Err(business_failure("PinyinKey", &e))
            }
            Some(pb::pinyin_key_response::Outcome::Result(r)) => Ok(reply_of(&r)),
            None => Err(no_outcome("PinyinKey")),
        }
    }

    /// Number-key selection: `index_in_page` is the index within the page; when `snapshot` is 0 the Gateway does not verify the snapshot.
    pub fn pinyin_select(
        &self,
        session_id: &str,
        index_in_page: u32,
        snapshot: u64,
    ) -> Result<PinyinReply, CallResult> {
        let message = pb::PinyinSelectRequest {
            session_id: session_id.to_string(),
            index_in_page,
            snapshot,
        };
        let response = call_with_deadline(
            self.select_timeout,
            self.connection
                .stub()
                .pinyin_select(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("PinyinSelect", &s))?;
        match response.outcome {
            Some(pb::pinyin_select_response::Outcome::Error(e)) => {
                Err(business_failure("PinyinSelect", &e))
            }
            Some(pb::pinyin_select_response::Outcome::Result(r)) => Ok(reply_of(&r)),
            None => Err(no_outcome("PinyinSelect")),
        }
    }

    pub fn pinyin_reset(&self, session_id: &str) -> Result<(), CallResult> {
        self.pinyin_reset_with(session_id, false)
    }

    /// Backspace right after a word was just committed: asks the Gateway to undo the count this commit added to the personal lexicon (decision 0037 / ADR 0037).
    /// There is no composition to reset, so this is a `PinyinReset` carrying only the undo flag.
    pub fn pinyin_retract_last_commit(&self, session_id: &str) -> Result<(), CallResult> {
        self.pinyin_reset_with(session_id, true)
    }

    fn pinyin_reset_with(&self, session_id: &str, retract: bool) -> Result<(), CallResult> {
        let message = pb::PinyinResetRequest {
            session_id: session_id.to_string(),
            retract_last_commit: retract,
        };
        let response = call_with_deadline(
            self.timeout,
            self.connection
                .stub()
                .pinyin_reset(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("PinyinReset", &s))?;
        match response.outcome {
            Some(pb::pinyin_reset_response::Outcome::Error(e)) => {
                Err(business_failure("PinyinReset", &e))
            }
            _ => Ok(()),
        }
    }

    /// `engines` is the engine preference for this press (see `speech_engines`); empty means no preference.
    /// `field_kind` is the kind of the focused input field; `Sensitive` makes the Gateway refuse with `SpeechNotAllowed` (decision 0037 addendum).
    /// `translate` is the translation direction for this utterance (`zh-en`, ...); empty is off (decision 0066).
    pub fn speech_press(&self, session_id: &str, engines: &[String], field_kind: pb::InputFieldKind, translate: &str) -> Result<(), CallResult> {
        self.press(session_id, engines, field_kind, translate, false, false, &[])
    }

    /// Starts continuous recording (decision 0078): sentences are cut at pauses until [`Client::speech_release`].
    pub fn speech_press_continuous(&self, session_id: &str, engines: &[String], field_kind: pb::InputFieldKind, translate: &str) -> Result<(), CallResult> {
        self.press(session_id, engines, field_kind, translate, true, false, &[])
    }

    /// A press whose audio this frontend records and uploads with [`AudioUpload`] (decision 0085).
    /// `own` names the lanes this frontend recognises itself (decision 0093).
    pub fn speech_press_client_audio(&self, session_id: &str, engines: &[String], field_kind: pb::InputFieldKind, translate: &str, own: &[String]) -> Result<(), CallResult> {
        self.press(session_id, engines, field_kind, translate, false, true, own)
    }

    /// The result of one of those lanes. A Gateway without the call answers UNIMPLEMENTED; the caller only logs it.
    pub fn speech_client_result(&self, session_id: &str, engine_id: &str, text: &str, failed: bool) -> Result<(), CallResult> {
        let message = pb::SpeechClientResultRequest {
            session_id: session_id.to_string(),
            engine_id: engine_id.to_string(),
            text: text.to_string(),
            failed,
        };
        call_with_deadline(self.speech_timeout, self.connection.stub().speech_client_result(tonic::Request::new(message)))
            .map_err(|s| transport_failure("SpeechClientResult", &s))?;
        Ok(())
    }

    fn press(&self, session_id: &str, engines: &[String], field_kind: pb::InputFieldKind, translate: &str, continuous: bool, client_audio: bool, own: &[String]) -> Result<(), CallResult> {
        let message = pb::SpeechPressRequest {
            session_id: session_id.to_string(),
            speech_engines: engines.to_vec(),
            field_kind: field_kind as i32,
            translate: translate.to_string(),
            continuous,
            client_audio,
            client_engines: own.to_vec(),
        };
        let response = call_with_deadline(
            self.speech_timeout,
            self.connection
                .stub()
                .speech_press(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("SpeechPress", &s))?;
        match response.outcome {
            Some(pb::speech_press_response::Outcome::Error(e)) => {
                Err(business_failure("SpeechPress", &e))
            }
            _ => Ok(()),
        }
    }

    pub fn speech_release(&self, session_id: &str) -> Result<(), CallResult> {
        let message = pb::SpeechReleaseRequest {
            session_id: session_id.to_string(),
        };
        let response = call_with_deadline(
            self.speech_timeout,
            self.connection
                .stub()
                .speech_release(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("SpeechRelease", &s))?;
        match response.outcome {
            Some(pb::speech_release_response::Outcome::Error(e)) => {
                Err(business_failure("SpeechRelease", &e))
            }
            _ => Ok(()),
        }
    }

    /// Reopens the previous choice card (double tap on the record key). On success the Gateway pushes a new `SpeechChoice` through the event stream (with no countdown);
    /// if there is none to reopen, it returns the business error `NoPreviousChoice`; an in-progress voice input is not affected on error.
    pub fn speech_reopen_choice(&self, session_id: &str) -> Result<(), CallResult> {
        let message = pb::SpeechReopenChoiceRequest {
            session_id: session_id.to_string(),
        };
        let response = call_with_deadline(
            self.speech_timeout,
            self.connection
                .stub()
                .speech_reopen_choice(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("SpeechReopenChoice", &s))?;
        match response.outcome {
            Some(pb::speech_reopen_choice_response::Outcome::Error(e)) => {
                Err(business_failure("SpeechReopenChoice", &e))
            }
            _ => Ok(()),
        }
    }

    pub fn speech_cancel(&self, session_id: &str) -> Result<(), CallResult> {
        let message = pb::SpeechCancelRequest {
            session_id: session_id.to_string(),
        };
        let response = call_with_deadline(
            self.speech_timeout,
            self.connection
                .stub()
                .speech_cancel(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("SpeechCancel", &s))?;
        match response.outcome {
            Some(pb::speech_cancel_response::Outcome::Error(e)) => {
                Err(business_failure("SpeechCancel", &e))
            }
            _ => Ok(()),
        }
    }

    /// Tells the Gateway how the voice text just inserted ended (decision 0064 step 8), so it can count it. Fire and forget: it returns at once and never waits, because it is called from the key path and from
    /// timers; a failure (no Gateway, a Gateway that does not know the call) is ignored. No text: a count, plus `decision_seq`, the number `SpeechFinal` carried (0 when it had none), which is how the Gateway
    /// knows which decision an `Undone` undid (step 9).
    pub fn report_speech_outcome(&self, session_id: &str, kind: pb::SpeechOutcomeKind, decision_seq: u64) {
        let request = pb::SpeechOutcomeRequest { session_id: session_id.to_string(), kind: kind as i32, decision_seq };
        let mut stub = self.connection.stub();
        let timeout = self.timeout;
        std::mem::drop(crate::connection::runtime().spawn(async move {
            let _ = tokio::time::timeout(timeout, stub.speech_outcome(request)).await;
        }));
    }

    /// Multi-engine choice card: `Move` moves the highlight to `index` (stops the countdown), `Confirm` confirms `index`.
    /// `choice_id` must be the one given by `SpeechChoice`.
    pub fn speech_choose(
        &self,
        session_id: &str,
        choice_id: u64,
        action: ChooseAction,
        index: u32,
    ) -> Result<(), CallResult> {
        self.speech_choose_request(pb::SpeechChooseRequest {
            session_id: session_id.to_string(),
            choice_id,
            action: action as i32,
            index,
            engine_id: String::new(),
            text: String::new(),
            translate: None,
            forks: Vec::new(),
        })
    }

    /// CONFIRM with a sentence put together from several items (decision 0088); an empty `text` is the plain CONFIRM of `index`.
    /// `translate` overrides the utterance's translation direction (decision 0090; `Some("")` for none, `None` keeps it).
    pub fn speech_confirm_text(&self, session_id: &str, choice_id: u64, index: u32, text: String, forks: Vec<pinshuo_proto::ui::ForkMark>, translate: Option<String>) -> Result<(), CallResult> {
        self.speech_choose_request(pb::SpeechChooseRequest {
            session_id: session_id.to_string(),
            choice_id,
            action: ChooseAction::Confirm as i32,
            index,
            engine_id: String::new(),
            text,
            translate,
            forks: forks.into_iter().map(|mark| pb::ForkMark { start: mark.start, len: mark.len, by_hand: mark.by_hand, flags: mark.flags }).collect(),
        })
    }

    /// While recognition is still in progress, a channel was tapped: immediately uses that channel's current text from `engine_id`; the Gateway pushes `SpeechFinal` and ends this segment.
    pub fn speech_pick_lane(&self, session_id: &str, engine_id: &str) -> Result<(), CallResult> {
        self.speech_choose_request(pb::SpeechChooseRequest {
            session_id: session_id.to_string(),
            choice_id: 0,
            action: ChooseAction::PickLane as i32,
            index: 0,
            engine_id: engine_id.to_string(),
            text: String::new(),
            translate: None,
            forks: Vec::new(),
        })
    }

    fn speech_choose_request(&self, message: pb::SpeechChooseRequest) -> Result<(), CallResult> {
        let response = call_with_deadline(
            self.speech_timeout,
            self.connection
                .stub()
                .speech_choose(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("SpeechChoose", &s))?;
        match response.outcome {
            Some(pb::speech_choose_response::Outcome::Error(e)) => {
                Err(business_failure("SpeechChoose", &e))
            }
            _ => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// Event streams
// ---------------------------------------------------------------------------

/// State shared between the stream task and its holder.
struct StreamShared {
    stopped: AtomicBool,
    cancel: Notify,
    /// `None`: no conclusion yet; `Some(true)`: the first event was received; `Some(false)`: the stream ended before the first event.
    ready: Mutex<Option<bool>>,
    ready_changed: Condvar,
}

impl StreamShared {
    fn mark_ready(&self, ok: bool) {
        let mut ready = self.ready.lock().unwrap_or_else(|e| e.into_inner());
        if ready.is_none() {
            *ready = Some(ok);
        }
        self.ready_changed.notify_all();
    }
}

/// Holder of an event stream: `stop()` or drop cancels the background task and waits for it to finish (with a limit).
struct StreamCore {
    shared: Arc<StreamShared>,
    done: Mutex<Option<mpsc::Receiver<()>>>,
}

impl StreamCore {
    fn spawn<E, Fut>(
        open: Fut,
        on_event: impl Fn(E) + Send + 'static,
        on_end: impl FnOnce(bool) + Send + 'static,
    ) -> Self
    where
        E: Send + 'static,
        Fut: std::future::Future<Output = Result<tonic::Response<tonic::Streaming<E>>, Status>>
            + Send
            + 'static,
    {
        let shared = Arc::new(StreamShared {
            stopped: AtomicBool::new(false),
            cancel: Notify::new(),
            ready: Mutex::new(None),
            ready_changed: Condvar::new(),
        });
        let (done_tx, done_rx) = mpsc::channel();
        let task_shared = shared.clone();
        runtime().spawn(async move {
            let ok = Self::run(&task_shared, open, on_event).await;
            task_shared.mark_ready(false); // ended without receiving the first event: waiters should not keep waiting
            if let Some(ok) = ok {
                if !task_shared.stopped.load(Ordering::SeqCst) {
                    on_end(ok);
                }
            }
            let _ = done_tx.send(());
        });
        Self {
            shared,
            done: Mutex::new(Some(done_rx)),
        }
    }

    /// Returns `None` if cancelled (no end reported); `Some(ok)`: the stream ended by itself, and `ok` true means it ended normally.
    async fn run<E, Fut>(shared: &StreamShared, open: Fut, on_event: impl Fn(E)) -> Option<bool>
    where
        Fut: std::future::Future<Output = Result<tonic::Response<tonic::Streaming<E>>, Status>>,
    {
        let opened = tokio::select! {
            biased;
            _ = shared.cancel.notified() => return None,
            opened = open => opened,
        };
        let mut stream = match opened {
            Ok(response) => response.into_inner(),
            Err(_) => return Some(false),
        };
        loop {
            let next = tokio::select! {
                biased;
                _ = shared.cancel.notified() => return None,
                next = stream.message() => next,
            };
            match next {
                Ok(Some(event)) => {
                    shared.mark_ready(true);
                    if !shared.stopped.load(Ordering::SeqCst) {
                        on_event(event);
                    }
                }
                Ok(None) => return Some(true),
                Err(_) => return Some(false),
            }
        }
    }

    fn wait_ready(&self, timeout: Duration) -> bool {
        let ready = self.shared.ready.lock().unwrap_or_else(|e| e.into_inner());
        let (ready, _) = self
            .shared
            .ready_changed
            .wait_timeout_while(ready, timeout, |state| state.is_none())
            .unwrap_or_else(|e| e.into_inner());
        *ready == Some(true)
    }

    fn stop(&self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.cancel.notify_one();
        let receiver = self.done.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(receiver) = receiver {
            // When stop is called on the runtime's own thread (e.g. inside an event callback) it must not wait: the task runs on this thread, so waiting would only run into the timeout.
            if tokio::runtime::Handle::try_current().is_err() {
                let _ = receiver.recv_timeout(Duration::from_secs(2));
            }
        }
    }
}

impl Drop for StreamCore {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The audio of one segment on its way to the Gateway (`SpeechAudioUpload`, decision 0085). Chunks sent into the channel before the upload starts are kept, so nothing said while
/// `SpeechPress` was running is lost. Dropping it without [`AudioUpload::finish`] lets the stream end by itself; the Gateway drops audio of a segment that has ended.
pub struct AudioUpload {
    done: std::sync::mpsc::Receiver<bool>,
}

impl AudioUpload {
    /// `chunks` carries 16 kHz s16le mono PCM; the upload ends when its sender is dropped.
    pub fn start(connection: &Connection, session_id: &str, chunks: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>) -> Self {
        let mut stub = connection.stub();
        let session_id = session_id.to_string();
        let requests = tokio_stream::StreamExt::map(tokio_stream::wrappers::UnboundedReceiverStream::new(chunks), move |pcm| pb::SpeechAudioUploadRequest {
            session_id: session_id.clone(),
            pcm,
        });
        let (done_tx, done) = std::sync::mpsc::channel();
        crate::connection::runtime().spawn(async move {
            let _ = done_tx.send(stub.speech_audio_upload(requests).await.is_ok());
        });
        Self { done }
    }

    /// Waits until the Gateway has all the audio (the sender must have been dropped). `false`: it failed or did not finish in time.
    pub fn finish(self, timeout: Duration) -> bool {
        self.done.recv_timeout(timeout).unwrap_or(false)
    }
}

/// The session event server stream (`SessionEvents`): reads events continuously in a background task and calls back. Callbacks run on the runtime's thread,
/// so they must hand events back to the framework's main thread themselves (see `host::MainPoster`). On drop or `stop()` it is cancelled and the task is waited for.
pub struct SessionEventStream {
    core: StreamCore,
}

impl SessionEventStream {
    /// `on_end(ok)`: called once when the stream ends by itself (not called after `stop()`); `ok` true means the server ended it normally.
    pub fn start(
        connection: &Connection,
        session_id: &str,
        on_event: impl Fn(pb::SessionEvent) + Send + 'static,
        on_end: impl FnOnce(bool) + Send + 'static,
    ) -> Self {
        let mut stub = connection.stub();
        let request = tonic::Request::new(pb::SessionEventsRequest {
            session_id: session_id.to_string(),
        });
        let open = async move { stub.session_events(request).await };
        Self {
            core: StreamCore::spawn(open, on_event, on_end),
        }
    }

    /// Waits for the first event to arrive (the Gateway pushes an initial status when a stream opens), to ensure the Gateway has registered the event stream before `SpeechPress` is sent.
    /// If the stream ends or times out before the first event, returns `false`.
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        self.core.wait_ready(timeout)
    }

    pub fn stop(&self) {
        self.core.stop();
    }
}

/// The pinyin event server stream (`PinyinEvents`): separate from the voice `SessionEvents`, it pushes only pinyin's own events (candidate updates after background merging,
/// composition drop). The Gateway does not push an initial event when a stream opens, so there is no `wait_ready`: a late stream registration does not lose events (if a composition drop happens before registration,
/// it is reported in the result of the next key press or selection). If the Gateway does not recognize this RPC (an old version), the stream ends at once with `on_end(false)`,
/// and composition drop still goes through voice's `SessionEvents` in that case.
pub struct PinyinEventStream {
    core: StreamCore,
}

impl PinyinEventStream {
    pub fn start(
        connection: &Connection,
        session_id: &str,
        on_event: impl Fn(pb::PinyinEvent) + Send + 'static,
        on_end: impl FnOnce(bool) + Send + 'static,
    ) -> Self {
        let mut stub = connection.stub();
        let request = tonic::Request::new(pb::PinyinEventsRequest {
            session_id: session_id.to_string(),
        });
        let open = async move { stub.pinyin_events(request).await };
        Self {
            core: StreamCore::spawn(open, on_event, on_end),
        }
    }

    pub fn stop(&self) {
        self.core.stop();
    }
}
