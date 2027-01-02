//! Speech sessions (G3): push-to-talk, drafts, final results, no speech, cancel, and mutual exclusion with pinyin (merged commit).
//!
//! Conventions with `protocol/client/client.proto`:
//! - SpeechPress starts recording (phase LISTENING), SpeechRelease releases and starts recognition (RECOGNIZING), SpeechCancel discards at any time.
//!   All three are unary RPCs that only return whether they were accepted; drafts, final results, no speech, phase changes and speech errors are all pushed via SessionEvents.
//! - Only one speech segment at a time per session. Before starting, the pinyin composition must be empty; otherwise PINYIN_COMPOSING is returned and the composition is kept.
//! - While a speech segment is in progress, pinyin keystrokes, paging and selection return SPEECH_IN_PROGRESS (see `pinyin::reject_during_speech`).
//!   Pinyin resumes after the segment ends (ENDED is pushed).
//! - The final result is pushed only once per segment.
//! - ENDED semantics: when the backend is reachable, the engine has been released by the time ENDED is pushed (see the cleanup below).
//!
//! Cleanup (G3 tuning 1): every path that ends a speech segment goes through the same function [`end_segment`]: normal end, timeout, cancel,
//! no speech, connection change (from the capability snapshot, or a probe on release), empty poll reply, and the frontend event stream dropping. It first goes through
//! [`release_on_engine`] to cancel this session's speech on the engine (a successful cancel, or the backend explicitly reporting that the session does not exist, both count as released),
//! and only then pushes speech_error (if any) and ENDED. CloseSession's release (`session::release`) also goes through the same
//! `release_on_engine`。
//! - If the cancel fails or times out (backend unavailable), it is recorded as a pending cancel (`speech_needs_cancel`), and the segment still ends.
//!   In that case ENDED may come before the engine is released; the cancel is made up before the next speech, cancel, release or pinyin call.
//! - The upper bound for waiting for the backend to become reachable is [`BACKEND_WAIT`], to cover reconnection after a silent restart. Within that bound, a call that did not reach the backend is retried; the cancel call itself is limited by the backend's request timeout.
//!
//! Correspondence with G2 pinyin (same mechanism):
//! - Connection: the backend connection (`Link`) is recorded when a segment starts. Afterwards, each recognition wake-up, after each reply, and when the capability snapshot changes
//!   (the event stream's pump calls [`sync_link`]), the connection is compared. A mismatch means the segment was lost: speech_error is reported and the segment ends.
//! - Silent restart: before release, GetHealth is probed once (as with pinyin), so an already-broken transport connection is rebuilt first, and then the connections are compared.
//! - If the backend may still hold the session (call timed out, transport failure, segment lost, final result unconfirmed), `speech_needs_cancel` is set,
//!   and SpeechCancel is made up before the next speech, cancel, release or pinyin call; failures are recorded in orphans (on release).
//!
//! Lifecycle of a speech segment (`Segment`):
//! - `Listening`: SpeechPress accepted, waiting for release.
//! - `Recognizing`: SpeechRelease accepted; the recognition task polls the backend (SpeechPoll) until a final result, no speech,
//!   an error, or a timeout (`speech_final_timeout_ms`). A final result, once confirmed by SpeechAck, likewise goes through cleanup.
//! - Ending (`end_segment`): the segment is cleared, the backend is cleaned up, then speech_error (if any) and ENDED are pushed. Afterwards any background work of the segment
//!   finds that it is stale and exits.
//!
//! Design decisions (choices for this phase, listed in the README):
//! - Starting speech requires the event stream to be open: results are delivered only via SessionEvents. Without a stream, INVALID_REQUEST is returned.
//! - Cancel semantics: as long as the local segment has ended, Cancel succeeds. A failed backend cancel is recorded as pending (`speech_needs_cancel`) and does not make Cancel fail.
//!   This makes Cancel idempotent in every state, and it never fails because the backend is unavailable.
//! - The event channel is unbounded (see `session.rs`); events are sent directly from code holding the lock, so there is no blocking send.
//! - The recognition timeout of a segment is counted from release; on timeout, speech_error (CAPABILITY_UNAVAILABLE) is pushed, then ENDED.
//!
//! Privacy: recognized text is passed and pushed only in memory, never logged. All error explanations are fixed text and contain no recognized text.

use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

use pinshuo_proto::client::{self as pb, session_event, SpeechPhase, TranslationStatus};
use pinshuo_proto::ingest::{EngineMissReason, SpeechMissKind};
use pinshuo_proto::engine::{
    self as eng, speech_ack_response, speech_cancel_response, speech_level_response,
    speech_poll_response, speech_poll_result, speech_press_response, speech_release_response,
    ErrorCode,
};

use crate::audio::{AudioConfig, SegmentAudio};
use crate::gateway::Link;
use crate::postprocess;
use crate::{BackendHandle, CallError, Capability};

use super::decision_log::SpeechTiming;
use super::error::Failure;
use super::finalize::{FinalizeRequest, Finalized};
use super::pinyin;
use super::session::{Core, Session, SessionState};
use super::taps::{self, Edge};
use pinshuo_chain::lifecycle::{Lifecycle, Outcome, Stage};

/// Wait between two polls. The fake backend's script is short, so this interval does not affect test speed.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Wait between two input-level reads during recording. The volume meter does not need to be faster, and should not burden the backend.
pub(crate) const LEVEL_INTERVAL: Duration = Duration::from_millis(100);

/// Level changes smaller than this are not pushed (quantization step), so the volume meter's event stream does not jitter around silence.
const LEVEL_STEP: f32 = 0.05;

/// Upper bound for waiting, during cleanup, for the backend to become reachable. After a silent restart the connection needs rebuilding; if it is still unreachable after this time, it is recorded as a pending cancel,
/// and the segment still ends (ENDED may come before the engine is released; see the module notes).
pub(crate) const BACKEND_WAIT: Duration = Duration::from_secs(1);

/// A speech segment in progress.
#[derive(Debug)]
pub(crate) struct Segment {
    /// The segment's number (see `SessionState::speech_gen`).
    pub gen: u64,
    /// The backend connection the segment is on. A connection change means the segment was lost.
    pub link: Link,
    /// The most recent draft pushed; used only for de-duplication.
    pub last_draft: Option<String>,
    /// Channels and choice state of multi-engine speech (decision 0007). None means a single-engine segment. For a multi-engine segment, `link` is the connection of the first channel and is only a placeholder.
    pub multi: Option<super::speech_multi::Multi>,
    /// The moment the press was accepted by the backend. Together with `released_at` it approximates the audio duration (audio does not pass through the Gateway); used only for call statistics (decision 0034).
    pub pressed_at: Instant,
    /// The moment the release was accepted by the backend; None while still recording.
    pub released_at: Option<Instant>,
    /// Audio collected by the Gateway itself, and each engine's push tasks (decision 0045). Present only when an engine that declares `audio-input` is involved; dropped with the segment when it ends.
    pub audio: Option<SegmentAudio>,
    /// The named lifecycle of this utterance (decision 0064). It is the one record of where the segment is: read it through `stage`, move it only through `enter`, `finish` and `close`.
    pub life: Lifecycle,
    /// True while the final text is being finalized off the session lock (decision 0066, `finalize`). The segment is still current, so a cancel, a focus loss or a close ends it as usual;
    /// but nothing else may finish it: a second press, release, choice or countdown is refused while this is set.
    pub emitting: bool,
    /// The translation direction the person chose for this utterance (`zh-en`, decision 0066), read from the press and checked; empty when none. It stays with the utterance: a reopened choice card uses it.
    pub translate: String,
    /// The GUID sent to every engine with this press (decision 0070, `SpeechPressRequest.utterance_id`). A poll result that echoes a different id is not this recognition's.
    pub engine_utterance: String,
}

/// A new GUID (version 4 layout) for one recognition (decision 0070). It is sent to every engine with the press and checked when they answer.
/// Random per process (the hasher is seeded by the OS), mixed with a counter and the clock, so two ids never repeat. It is an identity, not a secret.
pub(crate) fn new_utterance_guid() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let half = |salt: u64| {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(counter);
        hasher.write_u64(nanos);
        hasher.write_u64(salt);
        hasher.finish()
    };
    let (high, low) = (half(1), half(2));
    let high = (high & 0xffff_ffff_ffff_0fff) | 0x4000;
    let low = (low & 0x3fff_ffff_ffff_ffff) | 0x8000_0000_0000_0000;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        high >> 32,
        (high >> 16) & 0xffff,
        high & 0xffff,
        low >> 48,
        low & 0xffff_ffff_ffff
    )
}

/// Whether a poll result belongs to another recognition: the engine echoed an id and it is not the one sent. An empty echo (an engine that does not carry it) never counts as a mismatch.
pub(crate) fn belongs_to_other_utterance(expected: &str, echoed: &str) -> bool {
    !echoed.is_empty() && !expected.is_empty() && echoed != expected
}

impl Segment {
    /// A new lifecycle for a segment that starts now. Its id is the retained-audio id when there is one (decision 0056).
    pub(crate) fn new_life(audio: &Option<SegmentAudio>) -> Lifecycle {
        Lifecycle::new(audio.as_ref().and_then(SegmentAudio::retained_id).unwrap_or_default())
    }

    /// The stage the utterance is at; None once it has an outcome.
    pub(crate) fn stage(&self) -> Option<Stage> {
        self.life.stage()
    }

    /// Whether the key is still down (nothing released yet).
    pub(crate) fn is_listening(&self) -> bool {
        self.stage() == Some(Stage::Captured)
    }

    /// Whether the person has released and the engines are still working.
    pub(crate) fn is_recognizing(&self) -> bool {
        self.stage() == Some(Stage::Recognizing)
    }

    /// Moves the lifecycle to `stage`. Already there is not a move. A move the table forbids changes nothing: it is logged by name (never text) and is a bug in debug builds.
    pub(crate) fn enter(&mut self, stage: Stage) {
        if self.life.stage() == Some(stage) {
            return;
        }
        if let Err(rejected) = self.life.advance(stage) {
            eprintln!("utterance lifecycle: rejected move {:?} -> {:?}", rejected.from, rejected.to);
            debug_assert!(false, "utterance lifecycle: rejected move {rejected:?}");
        }
    }

    /// Ends the lifecycle with `outcome`. A second outcome is ignored: the first one stands.
    pub(crate) fn finish(&mut self, outcome: Outcome) {
        if self.life.outcome().is_some() {
            return;
        }
        if let Err(rejected) = self.life.finish(outcome) {
            eprintln!("utterance lifecycle: rejected end {:?} -> {:?}", rejected.from, rejected.to);
            debug_assert!(false, "utterance lifecycle: rejected end {rejected:?}");
        }
    }

    /// The person asked to cancel. It counts as `Cancelled` only while the Gateway can still cancel: once `SpeechFinal` is out the text is on its way and the lifecycle is the frontend's.
    pub(crate) fn cancel_by_person(&mut self) {
        if !matches!(self.life.stage(), None | Some(Stage::Finalizing)) {
            self.finish(Outcome::Cancelled);
        }
    }

    /// The segment is being torn down. Whatever has no outcome yet gets one, unless `SpeechFinal` is already out: then the frontend owns the utterance from here and the Gateway's part is complete.
    pub(crate) fn close(&mut self, failed: bool) {
        match self.life.stage() {
            None => {}
            Some(Stage::Finalizing) => {}
            // Ended without the person asking (focus loss, stream closed, session closed). A person's cancel has already set `Cancelled` before it gets here.
            Some(_) => self.finish(if failed { Outcome::Failed } else { Outcome::Lost }),
        }
    }

    /// The id of this utterance's retained audio (decision 0056); empty when nothing is being retained.
    pub(crate) fn utterance_id(&self) -> String {
        self.audio.as_ref().and_then(SegmentAudio::retained_id).unwrap_or_default().to_string()
    }

    /// Approximate audio duration (press to release) and the wait from release until now. None before release.
    pub(crate) fn timing(&self) -> Option<(std::time::Duration, std::time::Duration)> {
        let released = self.released_at?;
        Some((
            released.saturating_duration_since(self.pressed_at),
            Instant::now().saturating_duration_since(released),
        ))
    }
}

// ---------------------------------------------------------------------------
// Public entry points: one function per RPC
// ---------------------------------------------------------------------------

/// Starts speech (SpeechPress). `prefer` is the engine the frontend wants for this press (empty means no preference); it takes effect only for multi-engine, see `speech_multi::press`.
pub(crate) async fn press(core: &Arc<Core>, session: &Arc<Session>, prefer: &[String], field_kind: i32, translate: &str, client_audio: bool, client_engines: &[String]) -> Result<(), Failure> {
    // Decision 0037 addendum: voice is refused in a password or other sensitive input field, before anything starts: no capture, no engine press, no retained audio, nothing exported.
    if field_kind == pb::InputFieldKind::Sensitive as i32 {
        return Err(Failure::speech_not_allowed());
    }
    // `live` cancels pending speech sessions before returning.
    let mut st = pinyin::live(core, session).await?;
    if st.speech.is_some() || st.dictation.is_some() {
        return Err(Failure::speech_in_progress());
    }
    if !has_open_stream(&st) {
        return Err(Failure::speech_needs_event_stream());
    }
    if st.composition.is_some() {
        // The composition is not discarded: the frontend chooses a candidate or resets itself.
        return Err(Failure::pinyin_composing());
    }
    pinyin::retry_orphans(core).await;
    st.reopened = None; // a new segment replaces the reopened choice card
    st.reopen_emit = None; // and a confirm still being finalized for it is dropped

    // A press reads the engine list only once: it decides between the single-engine and multi-engine paths, and for multi-engine it also decides the engines.
    let engines = core.gateway.engine_list(crate::status::Capability::Speech);
    // Decision 0085: uploaded audio can only reach engines that declare audio-input; the others would read a microphone of their own.
    let (engines, fed) = if client_audio {
        let multi = engines.len() >= 2;
        let usable: Vec<String> = engines.into_iter().filter(|id| core.gateway.audio_input_declared_by(id)).collect();
        if (multi && usable.is_empty()) || (!multi && !core.gateway.audio_input_declared()) {
            return Err(Failure::speech_unavailable());
        }
        let audio = SegmentAudio::client(&AudioConfig::from_gateway(&core.gateway.config().gateway));
        if taps::retention_enabled(core) {
            audio.mark_recording();
        }
        (usable, Some(audio))
    } else {
        (engines, None)
    };
    // Decision 0093: a lane of the frontend's own needs uploaded audio, and an id that no configured engine has.
    let mut own: Vec<String> = Vec::new();
    for id in client_engines {
        let plain = !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if client_audio && plain && own.len() < 2 && !engines.contains(id) && !own.contains(id) {
            own.push(id.clone());
        }
    }
    if engines.len() >= 2 || (!own.is_empty() && !engines.is_empty()) {
        return super::speech_multi::press(core, session, &mut st, prefer, engines, direction_code(translate), fed, &own).await;
    }
    begin_single(core, session, &mut st, translate, fed).await
}

/// Starts a segment on the single speech engine. `fed` is audio the caller supplies (a dictation sentence, decision 0078); without it the Gateway captures, or the engine reads its own microphone.
/// The caller has made the checks of [`press`].
pub(crate) async fn begin_single(core: &Arc<Core>, session: &Arc<Session>, st: &mut SessionState, translate: &str, fed: Option<SegmentAudio>) -> Result<(), Failure> {
    let handle = speech_handle(core)?;
    let link = handle.link();
    let mut client = handle.client();
    // Engines that declare audio-input use only the audio the Gateway pushes (decision 0045): capture starts before the press, so offset 0 is not later than the press.
    // If capture cannot start, this segment is unavailable; the engine is not allowed to read another microphone.
    let mut audio = if fed.is_some() {
        fed
    } else if core.gateway.audio_input_declared() {
        match start_audio(core) {
            Some(audio) => Some(audio),
            None => return Err(Failure::speech_unavailable()),
        }
    } else {
        None
    };
    let engine_utterance = new_utterance_guid();
    let request = eng::SpeechPressRequest {
        session_id: session.id.clone(),
        utterance_id: engine_utterance.clone(),
    };
    let reply = match handle.call(client.speech_press(request)).await {
        Ok(reply) => reply.into_inner(),
        Err(_) => {
            // The call may already have taken effect on the backend; record it as a pending cancel.
            st.speech_needs_cancel = true;
            return Err(Failure::speech_unavailable());
        }
    };
    if !still_linked(core, link) {
        st.speech_needs_cancel = true;
        return Err(Failure::speech_unavailable());
    }
    match reply.outcome {
        Some(speech_press_response::Outcome::Result(())) => {
            if let Some(audio) = audio.as_mut() {
                audio.attach(handle.id(), handle.client(), session.id.clone());
            }
            let has_audio = audio.is_some();
            st.speech_gen += 1;
            let gen = st.speech_gen;
            st.speech = Some(Segment {
                gen,
                link,
                last_draft: None,
                multi: None,
                pressed_at: Instant::now(),
                released_at: None,
                life: Segment::new_life(&audio),
                emitting: false,
                translate: direction_code(translate),
                audio,
                engine_utterance,
            });
            if !emit_phase(st, SpeechPhase::Listening) {
                end_segment(core, session, st, gen, None).await;
                return Err(Failure::speech_needs_event_stream());
            }
            // When the Gateway captures audio itself, the level is computed directly from the capture (the backend is not asked); otherwise, if the backend declares an input level, it is fetched from the backend in the background.
            // Failure to get it does not affect the speech itself.
            if st.dictation.is_some() {
                // The dictation pushes the level of its own capture.
            } else if has_audio {
                tokio::spawn(audio_level_task(session.clone(), gen));
            } else if core.gateway.speech_level_declared() {
                tokio::spawn(level_task(core.clone(), session.clone(), gen, link));
            }
            Ok(())
        }
        Some(speech_press_response::Outcome::Error(error)) => {
            if error.code == ErrorCode::SessionSpeechInProgress as i32 {
                // The backend still holds this session's speech, but the Gateway has no such segment: record it as a pending cancel, to be cleared first next time.
                st.speech_needs_cancel = true;
            }
            Err(engine_failure(error.code))
        }
        None => {
            st.speech_needs_cancel = true;
            Err(Failure::internal("backend returned no result"))
        }
    }
}

/// Releases speech (SpeechRelease): starts recognition and polls the backend in the background until it ends.
pub(crate) async fn release(core: &Arc<Core>, session: &Arc<Session>) -> Result<(), Failure> {
    {
        let mut st = session.state.lock().await;
        if !st.closed {
            if let Some(dictation) = st.dictation.as_mut() {
                // Switching a dictation off (decision 0078): its task stops capturing, recognises what is left and then ends it.
                dictation.stopping = true;
                return Ok(());
            }
        }
    }
    release_segment(core, session).await
}

/// Ends the recording of the current segment and starts recognition.
pub(crate) async fn release_segment(core: &Arc<Core>, session: &Arc<Session>) -> Result<(), Failure> {
    // `live` cancels pending speech sessions before returning.
    let mut st = pinyin::live(core, session).await?;
    let (gen, expected, multi) = match &st.speech {
        Some(seg) if seg.is_listening() && !seg.emitting => (seg.gen, seg.link, seg.multi.is_some()),
        _ => return Err(Failure::not_in_speech()),
    };
    if multi {
        return super::speech_multi::release(core, session, &mut st, gen).await;
    }

    // First probe once through the current connection, so that a silently restarted transport connection is rebuilt before the comparison (see the G2 pinyin probe).
    probe(core).await;
    // If the probe fails, the handle has already marked speech unavailable and the connection has also changed: this is a lost segment, not a backend unavailability.
    if core.gateway.current_link_of(expected) != Some(expected) {
        end_segment(core, session, &mut st, gen, None).await;
        return Err(Failure::speech_lost());
    }
    let handle = match speech_handle_at(core, Some(expected)) {
        Ok(handle) => handle,
        Err(failure) => {
            end_segment(core, session, &mut st, gen, None).await;
            return Err(failure);
        }
    };
    if handle.link() != expected {
        end_segment(core, session, &mut st, gen, None).await;
        return Err(Failure::speech_lost());
    }
    let link = handle.link();
    let mut client = handle.client();
    // Stop capture first and let the push task send `end` out, then send release: by the time the engine receives SpeechRelease, the audio has all arrived.
    if let Some(audio) = st.speech.as_ref().filter(|seg| seg.gen == gen).and_then(|seg| seg.audio.as_ref()) {
        let drained = audio.drain().await;
        taps::emit(core, &Edge::Captured { audio, drained });
        audio.await_ends().await;
    }
    let request = eng::SpeechReleaseRequest {
        session_id: session.id.clone(),
    };
    let reply = match handle.call(client.speech_release(request)).await {
        Ok(reply) => reply.into_inner(),
        Err(_) => {
            end_segment(core, session, &mut st, gen, None).await;
            return Err(Failure::speech_unavailable());
        }
    };
    if !still_linked(core, link) {
        end_segment(core, session, &mut st, gen, None).await;
        return Err(Failure::speech_lost());
    }
    match reply.outcome {
        Some(speech_release_response::Outcome::Result(())) => {
            if let Some(seg) = st.speech.as_mut().filter(|seg| seg.gen == gen) {
                seg.enter(Stage::Recognizing);
                seg.released_at = Some(Instant::now());
            }
            if !emit_phase(&st, SpeechPhase::Recognizing) {
                end_segment(core, session, &mut st, gen, None).await;
                return Err(Failure::speech_needs_event_stream());
            }
            tokio::spawn(recognize(core.clone(), session.clone(), gen, link));
            Ok(())
        }
        Some(speech_release_response::Outcome::Error(error)) => {
            // Cleanup still cancels: if the engine still holds the session, cancelling releases it; if it no longer holds it, the reply is session-not-found, which likewise counts as released.
            end_segment(core, session, &mut st, gen, None).await;
            Err(engine_failure(error.code))
        }
        None => {
            end_segment(core, session, &mut st, gen, None).await;
            Err(Failure::internal("backend returned no result"))
        }
    }
}

/// Multi-engine speech choice (SpeechChoose). Returns UNKNOWN_SESSION when there is no multi-engine segment or no choice.
pub(crate) async fn choose(
    core: &Arc<Core>,
    session: &Arc<Session>,
    request: &pb::SpeechChooseRequest,
) -> Result<(), Failure> {
    super::speech_multi::choose(core, session, request).await
}

/// See `speech_multi::client_result`.
pub(crate) async fn client_result(core: &Arc<Core>, session: &Arc<Session>, id: &str, text: &str, failed: bool) {
    super::speech_multi::client_result(core, session, id, text, failed).await;
}

/// Reopens the previous choice card (SpeechReopenChoice). See `speech_multi::reopen`.
pub(crate) async fn reopen_choice(core: &Arc<Core>, session: &Arc<Session>) -> Result<(), Failure> {
    super::speech_multi::reopen(core, session).await
}

/// Cancels speech (SpeechCancel). Idempotent: succeeds immediately when there is no speech in progress and no pending backend session to cancel.
pub(crate) async fn cancel(core: &Arc<Core>, session: &Arc<Session>) -> Result<(), Failure> {
    // `live` cancels pending speech sessions before returning.
    let mut st = pinyin::live(core, session).await?;
    st.reopened = None; // Esc pressed on the reopened choice card
    st.reopen_emit = None; // ... also while its confirmed text is being finalized: that text is dropped
    let dictating = st.dictation.take().is_some(); // what was heard and not yet out is dropped with it
    if let Some(gen) = st.speech.as_ref().map(|seg| seg.gen) {
        record_cancelled(core, &st);
        if let Some(seg) = st.speech.as_mut() {
            seg.cancel_by_person();
        }
        end_segment(core, session, &mut st, gen, None).await;
    } else if dictating {
        emit_phase(&st, SpeechPhase::Ended);
    }
    Ok(())
}

/// The id of the single speech engine (empty when there is none). Only used for export events.
fn single_engine_id(core: &Core) -> String {
    core.gateway.engine_list(crate::Capability::Speech).into_iter().next().unwrap_or_default()
}

/// Export (decision 0053): the single speech engine heard nothing or failed. Does nothing when export is off.
fn record_single_miss(core: &Core, st: &SessionState, kind: SpeechMissKind, reason: EngineMissReason) {
    if core.export.is_some() {
        let timing = segment_timing(st.speech.as_ref(), None);
        taps::emit(core, &Edge::Missed { kind, timing: &timing, engines: &|| vec![(single_engine_id(core), reason)] });
    }
}

/// How long a single-engine utterance has taken (decision 0054): the key held and the wait since release. With an engine id, that engine's answer time is the same wait.
/// Zero when there is no segment or it has not been released.
fn segment_timing(seg: Option<&Segment>, engine: Option<&str>) -> SpeechTiming {
    let (hold, wait) = seg.and_then(Segment::timing).unwrap_or_default();
    let answered = engine.map(|id| vec![(id.to_string(), wait)]).unwrap_or_default();
    let utterance_id = seg.map(Segment::utterance_id).unwrap_or_default();
    SpeechTiming { hold, wait, answered, utterance_id, voiceprint: Default::default() }
}

/// Export (decision 0053): the user cancelled after releasing the key, while recognition was still running. Cancelling while the key is still held, or on the choice card, records nothing.
fn record_cancelled(core: &Core, st: &SessionState) {
    if core.export.is_none() || !st.speech.as_ref().is_some_and(Segment::is_recognizing) {
        return;
    }
    let timing = match st.speech.as_ref() {
        Some(seg) if seg.multi.is_some() => super::speech_multi::speech_timing(seg),
        seg => segment_timing(seg, None),
    };
    let pending = || {
        let pending = if st.speech.as_ref().is_some_and(|seg| seg.multi.is_some()) {
            super::speech_multi::pending_engines(st)
        } else {
            vec![single_engine_id(core)]
        };
        pending.into_iter().map(|id| (id, EngineMissReason::Pending)).collect()
    };
    taps::emit(core, &Edge::Missed { kind: SpeechMissKind::Cancelled, timing: &timing, engines: &pending });
}

/// The current connection of the speech segment, used by [`sync_link`]: a single-backend segment looks at its own backend; otherwise at the current route.
pub(crate) fn current_link(core: &Core, st: &SessionState) -> Option<Link> {
    match st.speech.as_ref() {
        Some(segment) if segment.multi.is_none() => core.gateway.current_link_of(segment.link),
        _ => core.gateway.link_for(Capability::Speech),
    }
}

/// Called by the event stream's pump when the capability snapshot changes (at stream open and on each change). If the segment's connection differs from the current speech connection,
/// the segment was lost: it is ended through cleanup, and speech_error and ENDED are pushed (through the event channel; the pump adds the sequence number).
/// Returns whether a segment was ended.
pub(crate) async fn sync_link(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    current: Option<Link>,
) -> bool {
    let Some(seg) = st.speech.as_ref() else {
        return false;
    };
    // Each channel of a multi-engine segment watches its own connection (see `speech_multi::lane_task`).
    if seg.multi.is_some() || Some(seg.link) == current {
        return false;
    }
    let gen = seg.gen;
    end_segment(core, session, st, gen, Some(Failure::speech_lost())).await;
    true
}

/// Called by the pump when the frontend's event stream drops (rather than the session being released). A segment with no receiver cannot complete, so it is ended and the backend session is cancelled.
/// If the session has already switched to a new event stream, or has been released, does nothing.
pub(crate) async fn stream_closed(core: &Core, session: &Session) {
    let mut st = session.state.lock().await;
    if st.closed || has_open_stream(&st) {
        return;
    }
    st.dictation = None;
    if let Some(gen) = st.speech.as_ref().map(|seg| seg.gen) {
        end_segment(core, session, &mut st, gen, None).await;
    }
}

// ---------------------------------------------------------------------------
// Recognition task
// ---------------------------------------------------------------------------

/// After release, polls the backend in the background until the segment ends. Does not hold the session's state lock while waiting for the backend.
async fn recognize(core: Arc<Core>, session: Arc<Session>, gen: u64, link: Link) {
    let limit = core.gateway.config().gateway.speech_final_timeout();
    let deadline = Instant::now() + limit;
    loop {
        if !is_active(&session, gen).await {
            return;
        }
        if Instant::now() >= deadline {
            let mut st = session.state.lock().await;
            end_segment(
                &core,
                &session,
                &mut st,
                gen,
                Some(Failure::speech_timeout()),
            )
            .await;
            return;
        }
        let handle = match speech_handle_at(&core, Some(link)) {
            Ok(handle) => handle,
            Err(failure) => {
                let mut st = session.state.lock().await;
                end_segment(&core, &session, &mut st, gen, Some(failure)).await;
                return;
            }
        };
        if handle.link() != link {
            let mut st = session.state.lock().await;
            end_segment(&core, &session, &mut st, gen, Some(Failure::speech_lost())).await;
            return;
        }

        let mut client = handle.client();
        let request = eng::SpeechPollRequest {
            session_id: session.id.clone(),
        };
        let reply = handle.call(client.speech_poll(request)).await;

        let mut st = session.state.lock().await;
        if !is_current(&st, gen) {
            return;
        }
        let reply = match reply {
            Ok(reply) => reply.into_inner(),
            Err(_) => {
                end_segment(
                    &core,
                    &session,
                    &mut st,
                    gen,
                    Some(Failure::speech_unavailable()),
                )
                .await;
                return;
            }
        };
        // The reply must come from the segment's connection; otherwise it cannot be determined to belong to this segment.
        if !still_linked(&core, link) {
            end_segment(&core, &session, &mut st, gen, Some(Failure::speech_lost())).await;
            return;
        }
        let result = match reply.outcome {
            Some(speech_poll_response::Outcome::Result(result)) => result,
            Some(speech_poll_response::Outcome::Error(error)) => {
                record_single_miss(&core, &st, SpeechMissKind::AllFailed, EngineMissReason::Failed);
                end_segment(
                    &core,
                    &session,
                    &mut st,
                    gen,
                    Some(engine_failure(error.code)),
                )
                .await;
                return;
            }
            None => {
                record_single_miss(&core, &st, SpeechMissKind::AllFailed, EngineMissReason::Failed);
                end_segment(
                    &core,
                    &session,
                    &mut st,
                    gen,
                    Some(Failure::internal("backend returned no result")),
                )
                .await;
                return;
            }
        };
        // Decision 0070: the engine says this result belongs to another recognition (a late answer of an earlier one). Do not use it: end this segment, the cleanup cancels the engine,
        // and the person presses again. Nothing of the text is logged.
        let expected = st.speech.as_ref().filter(|seg| seg.gen == gen).map_or("", |seg| seg.engine_utterance.as_str());
        if belongs_to_other_utterance(expected, &result.utterance_id) {
            eprintln!("pinshuo-gateway: speech result of another recognition dropped");
            record_single_miss(&core, &st, SpeechMissKind::AllFailed, EngineMissReason::Failed);
            end_segment(&core, &session, &mut st, gen, Some(Failure::speech_lost())).await;
            return;
        }
        match result.state {
            Some(speech_poll_result::State::Pending(_)) => {}
            Some(speech_poll_result::State::Draft(draft)) => {
                let fresh = match st.speech.as_mut().filter(|seg| seg.gen == gen) {
                    Some(seg) if seg.last_draft.as_deref() != Some(draft.text.as_str()) => {
                        seg.last_draft = Some(draft.text.clone());
                        true
                    }
                    _ => false,
                };
                if fresh
                    && !send_event(
                        &st,
                        session_event::Event::Draft(pb::SpeechDraft { text: draft.text }),
                    )
                {
                    end_segment(&core, &session, &mut st, gen, None).await;
                    return;
                }
            }
            Some(speech_poll_result::State::FinalResult(fin)) => {
                // One speech segment completed: record audio duration and post-release wait for real-time-factor statistics (decision 0034). No text.
                if let Some((audio, wait)) = st.speech.as_ref().filter(|seg| seg.gen == gen).and_then(Segment::timing) {
                    handle.note_speech_segment(audio, wait);
                }
                // Vocabulary replacement applies only to the final text; the draft keeps the engine's original, and the UI shows "corrected" based on that.
                let text = core.gateway.correct_speech(&fin.text).text;
                // Export (decision 0049): there is only one speech engine, so there is no choice.
                let decision_seq = if core.export.is_some() {
                    let engine = core.gateway.engine_list(crate::Capability::Speech).into_iter().next().unwrap_or_default();
                    let selection = pinshuo_proto::ingest::SpeechSelection::SingleEngine;
                    let timing = segment_timing(st.speech.as_ref().filter(|seg| seg.gen == gen), Some(&engine));
                    let lanes = || vec![(engine.clone(), fin.text.clone())];
                    taps::emit_selected(&core, selection, &text, std::slice::from_ref(&engine), None, &timing, &lanes)
                } else {
                    None
                };
                // With a finalizer wired the push happens off the lock, later (decision 0066); the task there does what follows here.
                let fallback = match defer_final(&core, &session, &mut st, gen, text, decision_seq, After::Ack(link)) {
                    Ok(()) => return,
                    Err(fallback) => fallback,
                };
                if !push_final(&core, &mut st, fallback.text, decision_seq, fallback.translation) {
                    end_segment(&core, &session, &mut st, gen, None).await;
                    return;
                }
                drop(st);
                // The final result has been sent: confirm with the backend, then end the segment through cleanup.
                ack(&core, &session, gen, link).await;
                return;
            }
            Some(speech_poll_result::State::NoSpeech(_)) => {
                record_single_miss(&core, &st, SpeechMissKind::NoSpeech, EngineMissReason::NoSpeech);
                note_missed(&mut st);
                // Push no_speech first, then end the segment through cleanup (cleanup cancels; if the backend has already ended the session, the reply is session-not-found, which likewise counts as released).
                send_event(&st, session_event::Event::NoSpeech(pb::SpeechNoSpeech {}));
                end_segment(&core, &session, &mut st, gen, None).await;
                return;
            }
            None => {
                end_segment(
                    &core,
                    &session,
                    &mut st,
                    gen,
                    Some(Failure::internal("backend returned no result")),
                )
                .await;
                return;
            }
        }
        drop(st);
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// Starts audio capture for a speech segment (decision 0045). Returns `None` if it cannot start; the log records only the category of the cause, never audio.
pub(crate) fn start_audio(core: &Core) -> Option<SegmentAudio> {
    let config = AudioConfig::from_gateway(&core.gateway.config().gateway);
    match SegmentAudio::start(&config) {
        Ok(audio) => {
            if taps::retention_enabled(core) {
                audio.mark_recording();
            }
            Some(audio)
        }
        Err(reason) => {
            eprintln!("pinshuo-gateway: speech audio capture unavailable: {reason}");
            None
        }
    }
}

/// During recording (segment in Listening), reads the level captured by the Gateway itself every [`LEVEL_INTERVAL`] and pushes it to the frontend when it changes noticeably.
/// Like [`level_task`], it pushes only numbers, no audio, and does not log; it ends when the segment is no longer recording, the event stream drops, or the segment changes.
pub(crate) async fn audio_level_task(session: Arc<Session>, gen: u64) {
    let mut last_sent: Option<f32> = None;
    loop {
        {
            let st = session.state.lock().await;
            let level = match &st.speech {
                Some(seg) if seg.gen == gen && seg.is_listening() && !st.closed => {
                    seg.audio.as_ref().map(SegmentAudio::level)
                }
                _ => None,
            };
            let Some(level) = level else {
                return;
            };
            let step = (level.clamp(0.0, 1.0) / LEVEL_STEP).round() * LEVEL_STEP;
            if last_sent.map_or(true, |last| (step - last).abs() >= LEVEL_STEP / 2.0) {
                if !send_event(
                    &st,
                    session_event::Event::SpeechLevel(pb::SpeechLevel {
                        level: step.min(1.0),
                    }),
                ) {
                    return;
                }
                last_sent = Some(step);
            }
        }
        tokio::time::sleep(LEVEL_INTERVAL).await;
    }
}

/// During recording (segment in Listening), fetches the input level from the backend every [`LEVEL_INTERVAL`] and pushes it to the frontend when it changes noticeably.
///
/// Best effort: any failure (backend unreachable, refused, no level) just quietly ends this task and does not affect the speech segment.
/// For this it does not go through `BackendHandle::call`: that would mark the whole speech capability unavailable on a timeout or transport failure, but the level is only a decoration.
/// Pushes only numbers, no audio; does not log.
async fn level_task(core: Arc<Core>, session: Arc<Session>, gen: u64, link: Link) {
    let mut last_sent: Option<f32> = None;
    loop {
        {
            let st = session.state.lock().await;
            let listening = matches!(
                &st.speech,
                Some(seg) if seg.gen == gen && seg.is_listening()
            ) && !st.closed;
            if !listening {
                return;
            }
        }
        let Ok(handle) = speech_handle_at(&core, Some(link)) else {
            return;
        };
        if handle.link() != link {
            return;
        }
        let mut client = handle.client();
        let request = eng::SpeechLevelRequest {
            session_id: session.id.clone(),
        };
        let reply =
            tokio::time::timeout(handle.request_timeout(), client.speech_level(request)).await;
        let level = match reply {
            Ok(Ok(reply)) => match reply.into_inner().outcome {
                Some(speech_level_response::Outcome::Result(result)) => {
                    result.level.clamp(0.0, 1.0)
                }
                _ => return,
            },
            _ => return,
        };
        let step = (level / LEVEL_STEP).round() * LEVEL_STEP;
        if last_sent.map_or(true, |last| (step - last).abs() >= LEVEL_STEP / 2.0) {
            let st = session.state.lock().await;
            if !is_current(&st, gen) {
                return;
            }
            if !send_event(
                &st,
                session_event::Event::SpeechLevel(pb::SpeechLevel {
                    level: step.min(1.0),
                }),
            ) {
                return;
            }
            last_sent = Some(step);
        }
        tokio::time::sleep(LEVEL_INTERVAL).await;
    }
}

/// After the final result is sent: confirm with the backend, then end the segment through cleanup. If confirmation fails, the segment still ends (the final result was already delivered),
/// and the cleanup's cancel handles the backend again; if the cancel also fails, it is recorded as a pending cancel.
async fn ack(core: &Core, session: &Session, gen: u64, link: Link) {
    let _ = ack_on_engine(core, &session.id, Some(link)).await;
    let mut st = session.state.lock().await;
    end_segment(core, session, &mut st, gen, None).await;
}

async fn ack_on_engine(core: &Core, session_id: &str, held: Option<Link>) -> Result<(), Failure> {
    let handle = speech_handle_at(core, held)?;
    let mut client = handle.client();
    let request = eng::SpeechAckRequest {
        session_id: session_id.to_string(),
    };
    let reply = handle
        .call(client.speech_ack(request))
        .await
        .map_err(call_failure)?
        .into_inner();
    match reply.outcome {
        Some(speech_ack_response::Outcome::Result(())) => Ok(()),
        // The backend no longer has this session: the engine has been released, which is equivalent to a successful confirmation.
        Some(speech_ack_response::Outcome::Error(error))
            if error.code == ErrorCode::UnknownSession as i32 =>
        {
            Ok(())
        }
        Some(speech_ack_response::Outcome::Error(error)) => Err(engine_failure(error.code)),
        None => Err(Failure::internal("backend returned no result")),
    }
}

/// Sends SpeechCancel to the backend. If the backend has no such session (UNKNOWN_SESSION), it is treated as cancelled.
pub(crate) async fn cancel_on_engine(
    core: &Core,
    session_id: &str,
    held: Option<Link>,
) -> Result<(), Failure> {
    let handle = speech_handle_at(core, held)?;
    cancel_with(handle, session_id)
        .await
        .map_err(CancelError::into_failure)
}

/// Reason a cancel failed: the call did not reach the backend (the backend may be coming back, so it can be waited for), or the backend explicitly refused.
pub(crate) enum CancelError {
    Unreachable,
    Refused(Failure),
}

impl CancelError {
    fn into_failure(self) -> Failure {
        match self {
            CancelError::Unreachable => Failure::speech_unavailable(),
            CancelError::Refused(failure) => failure,
        }
    }
}

pub(crate) async fn cancel_with(
    handle: BackendHandle,
    session_id: &str,
) -> Result<(), CancelError> {
    let mut client = handle.client();
    let request = eng::SpeechCancelRequest {
        session_id: session_id.to_string(),
    };
    let reply = handle
        .call(client.speech_cancel(request))
        .await
        .map_err(|_| CancelError::Unreachable)?
        .into_inner();
    match reply.outcome {
        Some(speech_cancel_response::Outcome::Result(())) => Ok(()),
        Some(speech_cancel_response::Outcome::Error(error))
            if error.code == ErrorCode::UnknownSession as i32 =>
        {
            Ok(())
        }
        Some(speech_cancel_response::Outcome::Error(error)) => {
            Err(CancelError::Refused(engine_failure(error.code)))
        }
        None => Err(CancelError::Refused(Failure::internal("backend returned no result"))),
    }
}

/// Makes up a pending backend cancel (does not wait for the backend to reconnect). On success, clears the pending mark; on failure, keeps it to retry next time.
/// Speech, cancel, release and pinyin calls all call it before using the session (pinyin via `pinyin::live`).
pub(crate) async fn settle(core: &Core, st: &mut SessionState, session_id: &str) {
    if !st.speech_needs_cancel {
        return;
    }
    if multi_path(core, st) {
        // For a multi-engine segment in progress, each channel's engine already holds the session (lane_cancel is the list to cancel when the segment ends),
        // so these are not pending cancels to make up; cancelling now would cancel the recording session.
        if st.speech.is_some() {
            return;
        }
        super::speech_multi::release_lanes(core, session_id, st, Duration::ZERO).await;
        return;
    }
    if cancel_on_engine(core, session_id, None).await.is_ok() {
        st.speech_needs_cancel = false;
    }
}

/// Cancels the speech on the engine for a released session: the backend step shared by cleanup (`end_segment`) and CloseSession.
///
/// First marks the session as a pending cancel, then within [`BACKEND_WAIT`] waits for the backend to become reachable and cancels. When the call did not reach the backend (for example the connection just dropped,
/// and the Gateway still holds the old handle), it retries within the same bound; when the backend explicitly refuses, it does not retry. On a successful cancel, or when the backend explicitly reports
/// that the session does not exist, the pending-cancel mark is cleared; otherwise the mark stays and is made up before the next call. The caller calls it before pushing ENDED.
///
/// `multi` is the path this segment took (see [`multi_path`]). The caller obtains it before clearing the segment; asking again afterwards may give a different answer.
pub(crate) async fn release_on_engine(
    core: &Core,
    session_id: &str,
    st: &mut SessionState,
    multi: bool,
    held: Option<Link>,
) {
    if multi {
        super::speech_multi::release_lanes(core, session_id, st, BACKEND_WAIT).await;
        return;
    }
    st.speech_needs_cancel = true;
    let deadline = Instant::now() + BACKEND_WAIT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let Ok(handle) = handle_within(core, remaining, held).await else {
            return;
        };
        match cancel_with(handle, session_id).await {
            Ok(()) => {
                st.speech_needs_cancel = false;
                return;
            }
            Err(CancelError::Unreachable) if Instant::now() < deadline => {
                tokio::time::sleep(POLL_INTERVAL).await;
            }
            Err(_) => return,
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Ends the current segment. This is the only entry point for every path that ends a speech segment:
/// 1. Clear the segment (background work of the segment then finds it is stale and exits);
/// 2. Cancel this session's speech on the engine via [`release_on_engine`];
/// 3. Push speech_error (when `failure` is given) and ENDED.
///
/// Therefore, when the backend is reachable, the engine has been released by the time the client receives ENDED. If the segment is no longer `gen`, does nothing.
pub(crate) async fn end_segment(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    gen: u64,
    failure: Option<Failure>,
) {
    if !is_current(st, gen) {
        return;
    }
    let multi = multi_path(core, st);
    let held = st.speech.as_ref().map(|segment| segment.link);
    if let Some(seg) = st.speech.as_mut() {
        seg.close(failure.is_some());
    }
    st.speech = None;
    release_on_engine(core, &session.id, st, multi, held).await;
    end(st, failure);
}

/// Whether this speech segment takes the multi-engine path. While a segment is in progress it uses the segment's own path (`Segment::multi`) and does not change with backends registered later;
/// with no segment, it looks at the current engine list.
pub(crate) fn multi_path(core: &Core, st: &SessionState) -> bool {
    match &st.speech {
        Some(segment) => segment.multi.is_some(),
        None => super::speech_multi::enabled(core),
    }
}

/// Pushes speech_error (if any) and ENDED. May only be called after the backend cleanup of [`end_segment`].
fn end(st: &mut SessionState, failure: Option<Failure>) {
    if let Some(failure) = failure {
        send_event(st, session_event::Event::SpeechError(failure.to_proto()));
    }
    emit_phase(st, SpeechPhase::Ended);
}

pub(crate) fn is_current(st: &SessionState, gen: u64) -> bool {
    !st.closed && matches!(&st.speech, Some(seg) if seg.gen == gen)
}

async fn is_active(session: &Session, gen: u64) -> bool {
    let st = session.state.lock().await;
    is_current(&st, gen)
}

pub(crate) fn has_open_stream(st: &SessionState) -> bool {
    matches!(&st.events, Some(tx) if !tx.is_closed())
}

pub(crate) fn send_event(st: &SessionState, event: session_event::Event) -> bool {
    // A dictation (decision 0078) is one long utterance to the frontend: the phases, misses and cards of its sentences stay inside, and a sentence that failed is only counted.
    if let Some(dictation) = &st.dictation {
        match &event {
            session_event::Event::SpeechError(_) => {
                dictation.note_lost();
                return has_open_stream(st);
            }
            session_event::Event::SpeechPhase(_) | session_event::Event::NoSpeech(_) | session_event::Event::SpeechChoice(_) => return has_open_stream(st),
            _ => {}
        }
    }
    match &st.events {
        Some(tx) => tx.send(event).is_ok(),
        None => false,
    }
}

pub(crate) fn emit_phase(st: &SessionState, phase: SpeechPhase) -> bool {
    send_event(st, session_event::Event::SpeechPhase(phase as i32))
}

/// Pushes the final text of the current segment as `SpeechFinal` (with the decision number, step 9): the lifecycle enters `Finalizing`, the text goes through [`finalize_speech`], and the event is sent.
/// Returns whether the event went out. When it did not (no event stream) the utterance ends as `Failed`. Every `SpeechFinal` of a live segment goes through here (decision 0064).
pub(crate) fn push_final(core: &Core, st: &mut SessionState, text: String, decision_seq: Option<u64>, translation: TranslationStatus) -> bool {
    let text = finalize_speech(core, text);
    push_processed(st, text, decision_seq, translation)
}

/// The direction to keep with an utterance: the canonical form (`zh-en`) of what the press sent, or empty when it is empty or not a direction the Gateway knows. Never an error:
/// a frontend that sends something else (a newer one, a mistake) gets no translation, not a failed press.
pub(crate) fn direction_code(sent: &str) -> String {
    pinshuo_config::translate::parse_direction(sent).map(|direction| direction.code()).unwrap_or_default()
}

/// What `defer_final` hands back when it did not take the text: the text and what to say about its translation (`Skipped` when one was asked for and could not be tried).
pub(crate) struct Fallback {
    pub text: String,
    pub translation: TranslationStatus,
}

impl Fallback {
    fn plain(text: String) -> Self {
        Self { text, translation: TranslationStatus::Unspecified }
    }
}

/// What follows the push of a deferred final text (see [`defer_final`]): the multi-engine sites end the segment; the single-engine site confirms with the engine, which ends it through cleanup.
pub(crate) enum After {
    End,
    Ack(Link),
}

/// Hands the final text to the slow step of `finalize` when the Gateway has one, it wants this utterance and a slot is free: the rules run now, under the lock, the finalizer runs off it, and the push
/// (the lifecycle's `Finalizing`, the event, then `after`) happens in a task once the lock is taken again and the segment is still current. Returns `Ok(())` when it did; the caller then does nothing more with the segment.
/// Returns `Err(fallback)` when it did not (no finalizer, not wanted, or every slot busy): the caller pushes the text itself, exactly as before, with the status in the fallback.
/// `st.speech` must be the segment `gen` and be current.
pub(crate) fn defer_final(
    core: &Arc<Core>,
    session: &Arc<Session>,
    st: &mut SessionState,
    gen: u64,
    text: String,
    decision_seq: Option<u64>,
    after: After,
) -> Result<(), Fallback> {
    let Some(finalizer) = core.finalizer.as_ref() else {
        return Err(Fallback::plain(text));
    };
    let Some(translate) = st.speech.as_ref().filter(|seg| seg.gen == gen && !seg.emitting).map(|seg| seg.translate.clone()) else {
        return Err(Fallback::plain(text));
    };
    if !finalizer.hook.wants(&translate) {
        return Err(Fallback::plain(text));
    }
    let Some(permit) = take_slot(finalizer, &translate) else {
        return Err(Fallback { text, translation: skipped_if_asked(&translate) });
    };
    if let Some(seg) = st.speech.as_mut() {
        seg.emitting = true;
    }
    // The rules come first and the finalizer last (decision 0066): the text it returns is what is committed, and the rules do not touch it again.
    let ruled = finalize_speech(core, text);
    let hook = finalizer.hook.clone();
    let counters = finalizer.counters.clone();
    let budget = core.gateway.config().gateway.speech_final_timeout();
    let core = core.clone();
    let session = session.clone();
    tokio::spawn(async move {
        let done = run_finalizer(hook, permit, FinalizeRequest { text: ruled, translate, budget }).await;
        counters.record(done.translation);
        let mut st = session.state.lock().await;
        // A cancel, a focus loss, a closed session or a lost stream ended the segment during the wait and gave it its outcome. Nothing is pushed for it.
        if !is_current(&st, gen) || !matches!(&st.speech, Some(seg) if seg.emitting) {
            eprintln!("voice finalizer: the segment ended during the wait, nothing is pushed");
            return;
        }
        if let Some(seg) = st.speech.as_mut() {
            seg.emitting = false;
        }
        let sent = push_processed(&mut st, done.text, decision_seq, done.translation);
        match after {
            After::End => end_segment(&core, &session, &mut st, gen, None).await,
            After::Ack(_) if !sent => end_segment(&core, &session, &mut st, gen, None).await,
            After::Ack(link) => {
                drop(st);
                ack(&core, &session, gen, link).await;
            }
        }
    });
    Ok(())
}

/// A slot for one finalizer call, or `None` when every slot is busy (the machine is busy: the utterance goes out without the step). Counts only; the text is never logged.
fn take_slot(finalizer: &super::finalize::Finalizer, translate: &str) -> Option<tokio::sync::OwnedSemaphorePermit> {
    match finalizer.slots.clone().try_acquire_owned() {
        Ok(permit) => Some(permit),
        Err(_) => {
            eprintln!("voice finalizer: every slot busy, the text goes out unchanged");
            finalizer.counters.record(skipped_if_asked(translate));
            None
        }
    }
}

/// `Skipped` for an utterance that asked for a translation, nothing for one that did not.
fn skipped_if_asked(translate: &str) -> TranslationStatus {
    if translate.is_empty() {
        TranslationStatus::Unspecified
    } else {
        TranslationStatus::Skipped
    }
}

/// [`defer_final`] for the confirm on a reopened choice card, which has no segment and no lifecycle: the text is pushed as `SpeechFinal` and the end phase follows. `translate` is the direction stored
/// with the utterance that card belongs to. The pending push is dropped when the session closed, a new press or a cancel came (they clear `reopen_emit`), or the event stream is gone.
/// Returns `Err(fallback)` when nothing was deferred.
pub(crate) fn defer_reopened(core: &Arc<Core>, session: &Arc<Session>, st: &mut SessionState, text: String, translate: String) -> Result<(), Fallback> {
    let Some(finalizer) = core.finalizer.as_ref() else {
        return Err(Fallback::plain(text));
    };
    if !finalizer.hook.wants(&translate) {
        return Err(Fallback::plain(text));
    }
    let Some(permit) = take_slot(finalizer, &translate) else {
        return Err(Fallback { text, translation: skipped_if_asked(&translate) });
    };
    st.choice_seq += 1;
    let token = st.choice_seq;
    st.reopen_emit = Some(token);
    // The push goes to the event stream that was open at the confirm and to no other: if the frontend lost focus and came back with a new stream, the text is for a field it has left.
    // A weak sender, so that the wait does not keep a closed stream alive.
    let stream = st.events.as_ref().map(|tx| tx.downgrade());
    let ruled = finalize_speech(core, text);
    let hook = finalizer.hook.clone();
    let counters = finalizer.counters.clone();
    let budget = core.gateway.config().gateway.speech_final_timeout();
    let session = session.clone();
    tokio::spawn(async move {
        let done = run_finalizer(hook, permit, FinalizeRequest { text: ruled, translate, budget }).await;
        counters.record(done.translation);
        let mut st = session.state.lock().await;
        let same_stream = match (stream.and_then(|weak| weak.upgrade()), &st.events) {
            (Some(then), Some(now)) => now.same_channel(&then),
            _ => false,
        };
        if st.closed || st.speech.is_some() || st.reopen_emit != Some(token) || !same_stream {
            eprintln!("voice finalizer: the card was left during the wait, nothing is pushed");
            return;
        }
        st.reopen_emit = None;
        send_event(&st, session_event::Event::FinalResult(pb::SpeechFinal { text: done.text, decision_seq: 0, translation: done.translation as i32 }));
        emit_phase(&st, SpeechPhase::Ended);
    });
    Ok(())
}

/// Runs the finalizer on a blocking thread and waits for it, at most [`finalize::MAX_WAIT`](super::finalize::MAX_WAIT). A panic or a timeout gives back the text it was given, with `Failed` or `TimedOut`
/// when a translation was asked for. The permit moves into the thread, so a call that outlives the wait keeps its slot until it returns.
async fn run_finalizer(hook: Arc<dyn super::finalize::VoiceFinalizer>, permit: tokio::sync::OwnedSemaphorePermit, request: FinalizeRequest) -> Finalized {
    let source = request.text.clone();
    let asked = !request.translate.is_empty();
    let job = tokio::task::spawn_blocking(move || {
        let _slot = permit;
        hook.finalize(request)
    });
    let lost = |status: TranslationStatus| Finalized { text: source.clone(), translation: if asked { status } else { TranslationStatus::Unspecified } };
    match tokio::time::timeout(super::finalize::MAX_WAIT, job).await {
        Ok(Ok(done)) => done,
        Ok(Err(_)) => {
            eprintln!("voice finalizer: failed, the text goes out unchanged");
            lost(TranslationStatus::Failed)
        }
        Err(_) => {
            eprintln!("voice finalizer: no answer in time, the text goes out unchanged");
            lost(TranslationStatus::TimedOut)
        }
    }
}

/// Ends the multi-engine path: finalizes and pushes the text of the segment `gen`, then ends the segment. With a finalizer wired the push and the end happen later, off the lock (see [`defer_final`]).
pub(crate) async fn emit_and_end(core: &Arc<Core>, session: &Arc<Session>, st: &mut SessionState, gen: u64, text: String, decision_seq: Option<u64>) {
    let fallback = match defer_final(core, session, st, gen, text, decision_seq, After::End) {
        Ok(()) => return,
        Err(fallback) => fallback,
    };
    push_final(core, st, fallback.text, decision_seq, fallback.translation);
    end_segment(core, session, st, gen, None).await;
}

/// The push of a final text that the rules (and the finalizer) have already been through: the lifecycle enters `Finalizing` and the event goes out. See [`push_final`].
fn push_processed(st: &mut SessionState, text: String, decision_seq: Option<u64>, translation: TranslationStatus) -> bool {
    if let Some(seg) = st.speech.as_mut() {
        seg.enter(Stage::Finalizing);
    }
    let sent = send_event(st, session_event::Event::FinalResult(pb::SpeechFinal { text, decision_seq: decision_seq.unwrap_or(0), translation: translation as i32 }));
    if !sent {
        if let Some(seg) = st.speech.as_mut() {
            seg.finish(Outcome::Failed);
        }
    }
    sent
}

/// `SpeechFinal` for text that belongs to no live segment (a reopened choice card). No lifecycle moves. `decision_seq` is the number of the decision the text was recorded under, if it was (step 9);
/// a reopened card passes `None`, because the person is changing an earlier decision, not making a new one.
pub(crate) fn send_final(core: &Core, st: &SessionState, text: String, decision_seq: Option<u64>, translation: TranslationStatus) -> bool {
    send_event(
        st,
        session_event::Event::FinalResult(pb::SpeechFinal { text: finalize_speech(core, text), decision_seq: decision_seq.unwrap_or(0), translation: translation as i32 }),
    )
}

/// The engines heard nothing: the utterance ends as `Missed`. Called after the miss is recorded and before the segment is ended.
pub(crate) fn note_missed(st: &mut SessionState) {
    if let Some(seg) = st.speech.as_mut() {
        seg.finish(Outcome::Missed);
    }
}

/// The last step before a final voice text is pushed as `SpeechFinal` (ADR 0060). Every emit site calls this and nothing else, so what gets committed is decided in one place.
/// `text` is the selected text, already through exact and fuzzy vocabulary replacement. The choice card, the decision log and the evaluation corpus keep receiving that text, before this step:
/// the corpus compares the merge against the person's choice in the same (raw) domain, and the processed text can be recomputed from it with the same rules.
/// With `voice_postprocess` off (the default) the text passes through unchanged and nothing is logged.
pub(crate) fn finalize_speech(core: &Core, text: String) -> String {
    let Some(options) = core.gateway.config().gateway.voice_postprocess_options() else {
        return text;
    };
    let outcome = postprocess::run(&text, &options);
    // Status, rule counts and timing only: the text is never logged (ADR 0060).
    eprintln!(
        "voice post-processing: {}, rules {}, {} us",
        outcome.status.as_str(),
        outcome.counts_text(),
        outcome.elapsed.as_micros()
    );
    outcome.text
}

fn speech_handle(core: &Core) -> Result<BackendHandle, Failure> {
    speech_handle_at(core, None)
}

/// The backend used by the single-backend speech path. When there is a `held` connection (obtained at segment start or release), its backend is used: after a second backend is registered and the route becomes multi-backend,
/// this segment stays on its original backend (decision 0035); otherwise the current route is used.
fn speech_handle_at(core: &Core, held: Option<Link>) -> Result<BackendHandle, Failure> {
    let handle = match held {
        Some(link) => core.gateway.backend_at(link, Capability::Speech),
        None => core.gateway.backend_for(Capability::Speech),
    };
    handle.map_err(|_| Failure::speech_unavailable())
}

/// Waits for the speech backend to become reachable, up to `limit`. If it is unreachable, returns the most recent failure.
async fn handle_within(core: &Core, limit: Duration, held: Option<Link>) -> Result<BackendHandle, Failure> {
    let deadline = Instant::now() + limit;
    loop {
        match speech_handle_at(core, held) {
            Ok(handle) => return Ok(handle),
            Err(failure) if Instant::now() >= deadline => return Err(failure),
            Err(_) => tokio::time::sleep(POLL_INTERVAL).await,
        }
    }
}

fn still_linked(core: &Core, link: Link) -> bool {
    // Looks at this segment's own backend (see `speech_handle_at`), which is also true after the route becomes multi-backend.
    core.gateway.current_link_of(link) == Some(link)
}

/// Performs a health probe through the speech backend. The result is not used; its purpose is to let the transport connection finish rebuilding before the connections are compared.
async fn probe(core: &Core) {
    let Ok(handle) = speech_handle(core) else {
        return;
    };
    let mut client = handle.client();
    let _ = handle
        .call(client.get_health(eng::GetHealthRequest {}))
        .await;
}

fn call_failure(_: CallError) -> Failure {
    Failure::speech_unavailable()
}

/// Business error of the engine becomes a client error. The engine's explanation text is not forwarded.
pub(crate) fn engine_failure(code: i32) -> Failure {
    match ErrorCode::try_from(code).unwrap_or(ErrorCode::Unspecified) {
        ErrorCode::EngineUnavailable => Failure::speech_unavailable(),
        ErrorCode::EngineHeldByPinyin | ErrorCode::EngineHeldBySpeech => Failure::engine_busy(),
        ErrorCode::SessionSpeechInProgress => Failure::speech_in_progress(),
        ErrorCode::UnknownSession => Failure::speech_lost(),
        ErrorCode::InvalidRequest | ErrorCode::InvalidKey => {
            Failure::invalid_request("backend rejected the request parameters")
        }
        _ => Failure::internal("backend returned an uninterpretable speech result"),
    }
}
