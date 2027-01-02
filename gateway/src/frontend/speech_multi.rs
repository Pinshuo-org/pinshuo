//! Multi-engine speech (decision 0007): when `gateway.speech_engines` has two or more engines, each speech segment is sent to every engine for recognition at the same time.
//!
//! Relation to `speech.rs` (single engine): the single-engine path is unchanged. `speech::press` and `release` hand over to this module when several engines are configured;
//! the wrap-up in `end_segment`, the cancel completed by `settle`, and orphan retries also hand over to the "cancel per engine" here when several engines are configured.
//!
//! Lifecycle (one segment):
//! - Press: each engine gets one SpeechPress (concurrently). An engine that fails to start becomes a "failed lane" and the rest carry on; an error is raised only if all fail to start.
//!   Each lane that started has one polling task (`lane_task`), which polls the draft while recording and pushes a full `SpeechLanes` snapshot.
//! - Release: each lane still recording gets SpeechRelease and moves to recognizing; the overall timeout task (`speech_final_timeout_ms`) starts.
//! - Each lane reaches its terminal state independently: READY (has a final text; that engine is acknowledged at once), NO_SPEECH, or FAILED.
//! - When all lanes are terminal (or the overall timeout fires, and lanes not finished are marked failed), the results are summarised:
//!   no text -> no speech or error; only one kind of text after normalization -> merged, and SpeechFinal is pushed directly;
//!   two or more kinds -> SpeechChoice is pushed, the segment enters Choosing, and it waits for SpeechChoose or the countdown to fire and auto-select.
//! - The segment still ends only through `speech::end_segment`: cancel on every engine that may still hold the session, then push ENDED.
//!
//! The contract with the frontend is in the "multi-engine speech" section of `protocol/client/client.proto`.
//! Privacy: recognized text is passed and pushed only in memory, and is not logged.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use pinshuo_proto::client::{self as pb, session_event, ChooseAction, LaneState, SpeechPhase};
use pinshuo_proto::ingest::{EngineMissReason, ForkMark, SpeechMissKind, SpeechSelection};
use pinshuo_proto::engine::{
    self as eng, speech_ack_response, speech_level_response, speech_poll_response,
    speech_poll_result, speech_press_response, speech_release_response, ErrorCode,
};
use tokio::time::Instant;

use crate::gateway::Link;
use crate::BackendHandle;

use super::speech_history;
use super::decision_log::SpeechTiming;
use super::error::Failure;
use super::session::{Core, Orphan, Session, SessionState};
use super::speech::{
    cancel_with, defer_reopened, emit_and_end, emit_phase, end_segment, engine_failure, has_open_stream, is_current, send_event,
    send_final, CancelError,
    Segment, LEVEL_INTERVAL, POLL_INTERVAL,
};
use super::speech_align;
use super::speech_merge::{self, Item};
use super::taps::{self, Edge};
use crate::voiceprint;
use pinshuo_chain::lifecycle::Stage;

/// Interval for polling the draft while recording. The draft is only for display, so it does not need to be as tight as after release.
const LISTEN_POLL: Duration = Duration::from_millis(300);
/// If the recording level changes by less than this, it is not pushed.
const LEVEL_STEP: f32 = 0.05;

/// State of a multi-engine speech segment. Attached to [`Segment::multi`].
#[derive(Debug)]
pub(crate) struct Multi {
    /// Lanes, in the same order as `speech_engines` in the configuration.
    pub lanes: Vec<Lane>,
    /// The choice when the results disagree. None means the choice has not come yet, or the results were merged.
    pub choice: Option<Choice>,
    /// Snapshot of the lanes last pushed, used to de-duplicate.
    last_lanes: Option<Vec<(String, i32, String)>>,
    /// A time limit has been set for lagging lanes (set once, when the first final result appears).
    straggler_armed: bool,
    /// How often each configured engine was picked by people over the last 90 days; read once at press time and pushed with this segment's SpeechLanes and SpeechChoice to the UI.
    record: Vec<pb::EngineRecord>,
    /// The audio on its way to the voiceprint service (decision 0092): its key there, and whether it arrived.
    voiceprint: Option<(String, Option<tokio::task::JoinHandle<bool>>)>,
}

#[derive(Debug, Clone)]
pub(crate) struct Lane {
    pub id: String,
    /// The connection of a lane that started; None for a failed lane.
    pub link: Option<Link>,
    pub state: LaneState,
    pub text: String,
    /// Vocabulary score (the number of terms in the final text times the boost); only has a value after the final result. For sorting, see `speech_merge::group_scored`.
    pub score: u32,
    /// Time from release until this lane's final answer (text, or "heard nothing") arrived. None until then, and for failed lanes. Exported (decision 0054).
    pub answered: Option<Duration>,
    /// The lane was marked failed because it had not answered before a time limit (the straggler wait or the overall final timeout), not because it reported an error. Exported (decision 0054).
    pub timed_out: bool,
}

impl Lane {
    fn failed(id: &str) -> Self {
        Self {
            id: id.to_string(),
            link: None,
            state: LaneState::Failed,
            text: String::new(),
            score: 0,
            answered: None,
            timed_out: false,
        }
    }

    fn terminal(&self) -> bool {
        matches!(
            self.state,
            LaneState::Ready | LaneState::NoSpeech | LaneState::Failed
        )
    }
}

#[derive(Debug)]
pub(crate) struct Choice {
    pub id: u64,
    pub items: Vec<Item>,
    pub highlight: u32,
    pub auto_index: u32,
    pub differences: u32,
    pub total: Duration,
    /// The moment the countdown expires. None: no countdown, or the user has already touched it (stopped).
    pub deadline: Option<Instant>,
    /// The moment the choice card appeared. The exported decision event (decision 0049) uses it to work out how long the person considered.
    pub shown_at: Instant,
    /// The translation direction of the utterance, and whether the Gateway would translate a confirmed text (decision 0090): what the card says about it.
    pub translate: String,
    pub can_translate: bool,
    /// `LastChoice::composed` on a reopened card; empty on a new one.
    pub composed: String,
    /// What the voiceprint service said about the forks (decision 0092); empty until it answers, and on a reopened card.
    pub voice_votes: Vec<pb::VoiceVote>,
    /// The fork probability model of decision 0095, when one is fitted.
    pub fork_model: Option<pb::ForkModel>,
}

/// A vote that arrives later than this after the card appeared is not shown.
const VOICEPRINT_WAIT: Duration = Duration::from_millis(500);
/// A late answer is still waited for this long, so that the decision record has what was measured (decision 0092).
const VOICEPRINT_RECORD_WAIT: Duration = Duration::from_secs(10);
static VOICEPRINT_KEY: AtomicU64 = AtomicU64::new(1);

/// Whether a confirmed text asked to be translated would be (decision 0090). The direction only has to be a valid one.
fn can_translate(core: &Core) -> bool {
    core.finalizer.as_ref().is_some_and(|finalizer| finalizer.hook.wants("zh-en"))
}

/// The most recent choice kept by the Gateway; `SpeechReopenChoice` uses it to reopen the choice card. It holds only text, engine and counts, the same as what the choice card gives the UI.
/// `items` are each engine's raw results, one entry per lane in engine order; identical texts are not merged either. Reopening is to reselect among the engines' own results,
/// not to look at the merged synonym state. It is kept even when the lanes agreed at the time and no choice card was shown.
#[derive(Debug, Clone)]
pub(crate) struct LastChoice {
    pub items: Vec<Item>,
    pub differences: u32,
    /// Index in `items` of the lane that was finally selected at that time (confirmed by the person, or auto-selected by the countdown). When nothing was selected (cancelled, or replaced by a new speech), it is the lane of the auto-selected item.
    pub selected: u32,
    /// The sentence put together from several items (decision 0088) when that was what was confirmed last; empty otherwise. A reopened card starts from it.
    pub composed: String,
    pub record: Vec<pb::EngineRecord>,
    /// How long that utterance took (decision 0054); used by the exported decision when the card is confirmed or counts down.
    pub timing: SpeechTiming,
    /// The seq of the decision event exported for this speech (decision 0049); `None` when export is off or nothing has been selected yet. A later correction event after reopening points to it.
    pub decision_seq: Option<u64>,
    /// The translation direction of that utterance (decision 0066), empty for none. A reopened card translates the confirmed text the way that utterance was asked to be, not the way the toolbar says now.
    pub translate: String,
    /// Where the forks of the sentence confirmed last stand (decision 0091); empty when it did not come from the fork view.
    pub forks: Vec<ForkMark>,
}

/// More marks than any sentence has; a request with more is not believed.
const MAX_FORK_MARKS: usize = 256;

/// The marks of a CONFIRM (decision 0091) for the export. They are only recorded, so ones that do not fit the sentence are dropped, not refused.
fn fork_marks(request: &pb::SpeechChooseRequest) -> Vec<ForkMark> {
    let chars = request.text.chars().count() as u64;
    let fits = request.forks.len() <= MAX_FORK_MARKS && request.forks.iter().all(|mark| u64::from(mark.start) + u64::from(mark.len) <= chars);
    if !fits {
        return Vec::new();
    }
    request.forks.iter().map(|mark| ForkMark { start: mark.start, len: mark.len, by_hand: mark.by_hand, flags: mark.flags }).collect()
}

/// Keeps the audio of a confirmed utterance for its own, longer time (decision 0091), off the session lock.
fn keep_confirmed_audio(core: &Core, utterance_id: &str) {
    if let Some(config) = crate::retain::RetainConfig::from_gateway(&core.gateway.config().gateway) {
        let id = utterance_id.to_string();
        std::mem::drop(tokio::task::spawn_blocking(move || crate::retain::pin(&config, &id)));
    }
}

/// How long the most recent utterance took (decision 0054), kept with the saved choice; empty when there is none.
fn last_choice_timing(core: &Core) -> SpeechTiming {
    core.last_choice().as_ref().map(|last| last.timing.clone()).unwrap_or_default()
}

/// Each engine's own results from the most recent choice (engine id, text), for the exported decision event (decision 0049).
fn last_choice_lanes(core: &Core) -> Vec<(String, String)> {
    core.last_choice()
        .as_ref()
        .map(|last| {
            last.items
                .iter()
                .filter_map(|item| Some((item.engine_ids.first()?.clone(), item.text.clone())))
                .collect()
        })
        .unwrap_or_default()
}

/// Raw results of each engine: one entry per lane, not merged by text (drop those with no text after normalization).
fn raw_items(results: &[(String, String, u32)]) -> Vec<Item> {
    results
        .iter()
        .filter(|(_, text, _)| !speech_merge::normalize(text).is_empty())
        .map(|(engine, text, score)| Item {
            engine_ids: vec![engine.clone()],
            text: text.clone(),
            score: *score,
        })
        .collect()
}

/// Which lane of the raw list corresponds to a merged item: the lane of its first engine.
fn raw_position(raw: &[Item], merged: &Item) -> u32 {
    raw.iter()
        .position(|item| item.engine_ids.first().is_some_and(|id| merged.engine_ids.contains(id)))
        .unwrap_or(0) as u32
}

/// Whether the lanes need the multi-engine path: the engine list (written or automatically derived) has two or more entries.
pub(crate) fn enabled(core: &Core) -> bool {
    core.gateway.multi_speech()
}

/// Engine ids that started successfully (with a link) in this segment, in lane order. The selection-rate bar lists only these.
fn started_ids(lanes: &[Lane]) -> Vec<String> {
    lanes
        .iter()
        // A lane the frontend recognises itself (decision 0093) has no link; a failed press has none either, but is not listening.
        .filter(|lane| lane.link.is_some() || lane.state == LaneState::Listening)
        .map(|lane| lane.id.clone())
        .collect()
}

/// Choose the engines to use from this press's preference: intersect the configuration with the preference, keeping configuration order (i.e. priority).
/// With an empty preference, use all configured engines; this is not a fallback. With a non-empty preference but an empty intersection, ignore the preference, use all configured engines, and return `fell_back = true`.
/// Unknown ids in the preference are not an error; they just do not take part in the intersection.
pub(crate) fn select(configured: &[String], prefer: &[String]) -> (Vec<String>, bool) {
    if prefer.is_empty() {
        return (configured.to_vec(), false);
    }
    let chosen: Vec<String> = configured
        .iter()
        .filter(|id| prefer.contains(id))
        .cloned()
        .collect();
    if chosen.is_empty() {
        (configured.to_vec(), true)
    } else {
        (chosen, false)
    }
}

// ---------------------------------------------------------------------------
// Press and release
// ---------------------------------------------------------------------------

/// Start a multi-engine speech segment. The caller (`speech::press`) has already checked the session, the event stream and the pinyin composition.
/// `configured` is the engine list read at this press (in order); the caller reads it once, and this function does not read the registry again.
/// `prefer` is the frontend's engine preference for this press, see [`select`]. This segment's lanes include only the chosen engines; release, polling,
/// cancel, choice and sorting all look only at these lanes.
pub(crate) async fn press(
    core: &Arc<Core>,
    session: &Arc<Session>,
    st: &mut SessionState,
    prefer: &[String],
    configured: Vec<String>,
    translate: String,
    fed: Option<crate::audio::SegmentAudio>,
    client_engines: &[String],
) -> Result<(), Failure> {
    let (ids, fell_back) = select(&configured, prefer);
    if fell_back {
        eprintln!(
            "multi-engine speech: none of the preferred engines are in the configuration; ignoring the preference and using all {} engines",
            ids.len()
        );
    }
    let session_id = session.id.clone();
    // One GUID for this recognition, sent to every engine with its press (decision 0070).
    let engine_utterance = super::speech::new_utterance_guid();
    // Engines that declare audio-input use only the audio the Gateway pushes (decision 0045): if any such engine is present, start one capture first, then press each engine.
    // If capture fails to start, those engines' lanes fail directly (they are not pressed), and the other lanes carry on.
    let audio_lanes: Vec<bool> = ids
        .iter()
        .map(|id| core.gateway.audio_input_declared_by(id))
        .collect();
    let mut audio = if fed.is_some() {
        fed
    } else if audio_lanes.iter().any(|wants| *wants) {
        super::speech::start_audio(core)
    } else {
        None
    };
    let audio_ok = audio.is_some();
    let attempts = join_all(ids.iter().zip(&audio_lanes).map(|(id, wants)| async {
        if *wants && !audio_ok {
            return LanePress::Failed {
                maybe_held: false,
                failure: None,
            };
        }
        press_lane(core, id, &session_id, &engine_utterance).await
    }))
    .await;

    let mut lanes = Vec::new();
    let mut last_failure = Failure::speech_unavailable();
    for (id, attempt) in ids.iter().zip(attempts) {
        match attempt {
            LanePress::Listening { link, maybe_held } => {
                if maybe_held {
                    st.lane_cancel.insert(id.clone());
                }
                lanes.push(Lane {
                    id: id.clone(),
                    link: Some(link),
                    state: LaneState::Listening,
                    text: String::new(),
                    score: 0,
                    answered: None,
                    timed_out: false,
                });
            }
            LanePress::Failed {
                maybe_held,
                failure,
            } => {
                if maybe_held {
                    st.lane_cancel.insert(id.clone());
                }
                if let Some(failure) = failure {
                    last_failure = failure;
                }
                lanes.push(Lane::failed(id));
            }
        }
    }
    st.speech_needs_cancel = !st.lane_cancel.is_empty();
    let Some(first_link) = lanes.iter().find_map(|lane| lane.link) else {
        return Err(last_failure);
    };
    // Decision 0093: lanes the frontend recognises itself come last, so a configured engine wins a tie. They have no backend: nothing is pressed, polled or acknowledged.
    for id in client_engines {
        lanes.push(Lane { state: LaneState::Listening, ..Lane::failed(id) });
    }

    // Selection-rate record: read a small file on a blocking thread; on failure treat it as absent. Only list the engines that actually started in this segment
    // (those not connected at press time, unavailable, or whose press failed are not listed); engines that did not start do not appear in the selection-rate bar.
    let record = {
        let core = core.clone();
        let started = started_ids(&lanes);
        tokio::task::spawn_blocking(move || core.history.record(&started))
            .await
            .unwrap_or_default()
    };

    st.speech_gen += 1;
    let gen = st.speech_gen;
    let running: Vec<(usize, String, Link)> = lanes
        .iter()
        .enumerate()
        .filter_map(|(i, lane)| lane.link.map(|link| (i, lane.id.clone(), link)))
        .collect();
    // Each lane that pressed successfully and declares audio-input gets a push task; if there are none, do not keep a capture.
    let mut audio_attached = false;
    if let Some(sink) = audio.as_mut() {
        for (_, id, _) in &running {
            if !core.gateway.audio_input_declared_by(id) {
                continue;
            }
            if let Ok(handle) = core.gateway.speech_backend(id) {
                sink.attach(id, handle.client(), session_id.clone());
                audio_attached = true;
            }
        }
    }
    let audio = audio.filter(|_| audio_attached);
    let has_audio = audio.is_some();
    st.speech = Some(Segment {
        gen,
        link: first_link,
        last_draft: None,
        multi: Some(Multi {
            lanes,
            choice: None,
            last_lanes: None,
            straggler_armed: false,
            record,
            voiceprint: None,
        }),
        pressed_at: Instant::now(),
        released_at: None,
        life: Segment::new_life(&audio),
        emitting: false,
        translate,
        audio,
        engine_utterance,
    });
    if !emit_phase(st, SpeechPhase::Listening) {
        end_segment(core, session, st, gen, None).await;
        return Err(Failure::speech_needs_event_stream());
    }
    emit_lanes(st);
    if st.dictation.is_some() {
        // The dictation pushes the level of its own capture.
    } else if has_audio {
        // The Gateway captured the audio itself: the level is computed directly from the capture, and the backends are no longer asked.
        tokio::spawn(super::speech::audio_level_task(session.clone(), gen));
    } else if let Some((_, id, link)) = running
        .iter()
        .find(|(_, id, _)| core.gateway.speech_level_declared_by(id))
        .cloned()
    {
        tokio::spawn(level_task(core.clone(), session.clone(), gen, id, link));
    }
    for (index, id, link) in running {
        tokio::spawn(lane_task(
            core.clone(),
            session.clone(),
            gen,
            index,
            id,
            link,
        ));
    }
    Ok(())
}

enum LanePress {
    Listening {
        link: Link,
        maybe_held: bool,
    },
    Failed {
        maybe_held: bool,
        failure: Option<Failure>,
    },
}

async fn press_lane(core: &Core, id: &str, session_id: &str, utterance_id: &str) -> LanePress {
    let Ok(handle) = core.gateway.speech_backend(id) else {
        return LanePress::Failed {
            maybe_held: false,
            failure: None,
        };
    };
    let link = handle.link();
    let mut client = handle.client();
    let request = eng::SpeechPressRequest {
        session_id: session_id.to_string(),
        utterance_id: utterance_id.to_string(),
    };
    match handle.call(client.speech_press(request)).await {
        Ok(reply) => match reply.into_inner().outcome {
            Some(speech_press_response::Outcome::Result(())) => {
                if core.gateway.link_of(id) == Some(link) {
                    LanePress::Listening {
                        link,
                        maybe_held: true,
                    }
                } else {
                    LanePress::Failed {
                        maybe_held: true,
                        failure: None,
                    }
                }
            }
            Some(speech_press_response::Outcome::Error(error)) => LanePress::Failed {
                maybe_held: error.code == ErrorCode::SessionSpeechInProgress as i32,
                failure: Some(engine_failure(error.code)),
            },
            None => LanePress::Failed {
                maybe_held: true,
                failure: None,
            },
        },
        // The call may already have taken effect on the backend.
        Err(_) => LanePress::Failed {
            maybe_held: true,
            failure: None,
        },
    }
}

/// Release: each lane that is recording gets SpeechRelease. The caller has confirmed the segment is in Listening.
pub(crate) async fn release(
    core: &Arc<Core>,
    session: &Arc<Session>,
    st: &mut SessionState,
    gen: u64,
) -> Result<(), Failure> {
    let targets: Vec<(usize, String, Link)> =
        match st.speech.as_ref().and_then(|seg| seg.multi.as_ref()) {
            Some(multi) => multi
                .lanes
                .iter()
                .enumerate()
                .filter(|(_, lane)| lane.state == LaneState::Listening)
                .filter_map(|(i, lane)| lane.link.map(|link| (i, lane.id.clone(), link)))
                .collect(),
            None => return Err(Failure::not_in_speech()),
        };
    let session_id = session.id.clone();
    // Stop the capture first and let the push task send `end` out, then send the release (decision 0045).
    let no_learn = st.no_learn;
    let mut voiceprint = None;
    if let Some(audio) = st
        .speech
        .as_ref()
        .filter(|seg| seg.gen == gen)
        .and_then(|seg| seg.audio.as_ref())
    {
        let drained = audio.drain().await;
        taps::emit(core, &Edge::Captured { audio, drained });
        // The voiceprint service encodes while the engines recognize; not for a field whose input is not to be learnt from.
        if let Some(socket) = core.gateway.config().gateway.speech_voiceprint_socket.clone().filter(|_| drained && !no_learn) {
            let key = format!("{}-{}", std::process::id(), VOICEPRINT_KEY.fetch_add(1, Ordering::Relaxed));
            let (name, pcm) = (key.clone(), audio.pcm());
            voiceprint = Some((key, Some(tokio::spawn(async move { voiceprint::encode(&socket, &name, &pcm).await }))));
        }
        audio.await_ends().await;
    }
    let results = join_all(
        targets
            .iter()
            .map(|(_, id, link)| release_lane(core, id, *link, &session_id)),
    )
    .await;
    if !is_current(st, gen) {
        return Err(Failure::speech_lost());
    }
    let mut last_failure = Failure::speech_unavailable();
    if let Some(multi) = st.speech.as_mut().and_then(|seg| seg.multi.as_mut()) {
        multi.voiceprint = voiceprint;
        for ((index, _, _), result) in targets.iter().zip(results) {
            match result {
                Ok(()) => multi.lanes[*index].state = LaneState::Recognizing,
                Err(failure) => {
                    eprintln!("multi-engine speech: engine {} failed at release", multi.lanes[*index].id);
                    last_failure = failure;
                    multi.lanes[*index].state = LaneState::Failed;
                }
            }
        }
        // A lane the frontend recognises (decision 0093) has no release of its own; it now waits for its result.
        for lane in multi.lanes.iter_mut().filter(|lane| lane.link.is_none() && lane.state == LaneState::Listening) {
            lane.state = LaneState::Recognizing;
        }
        if multi.lanes.iter().all(Lane::terminal) {
            end_segment(core, session, st, gen, None).await;
            return Err(last_failure);
        }
    }
    if let Some(seg) = st.speech.as_mut().filter(|seg| seg.gen == gen) {
        seg.enter(Stage::Recognizing);
        seg.released_at = Some(Instant::now());
    }
    if !emit_phase(st, SpeechPhase::Recognizing) {
        end_segment(core, session, st, gen, None).await;
        return Err(Failure::speech_needs_event_stream());
    }
    emit_lanes(st);
    tokio::spawn(timeout_task(
        core.clone(),
        session.clone(),
        gen,
        Instant::now() + core.gateway.config().gateway.speech_final_timeout(),
    ));
    Ok(())
}

async fn release_lane(core: &Core, id: &str, link: Link, session_id: &str) -> Result<(), Failure> {
    let handle = core
        .gateway
        .speech_backend(id)
        .map_err(|_| Failure::speech_unavailable())?;
    if handle.link() != link {
        return Err(Failure::speech_lost());
    }
    let mut client = handle.client();
    let request = eng::SpeechReleaseRequest {
        session_id: session_id.to_string(),
    };
    let reply = handle
        .call(client.speech_release(request))
        .await
        .map_err(|_| Failure::speech_unavailable())?
        .into_inner();
    match reply.outcome {
        Some(speech_release_response::Outcome::Result(())) => Ok(()),
        Some(speech_release_response::Outcome::Error(error)) => Err(engine_failure(error.code)),
        None => Err(Failure::internal("后端没有返回结果")),
    }
}

/// The result of a lane the frontend recognised itself (SpeechClientResult, decision 0093). Anything that does not match a waiting lane of the current segment is dropped.
pub(crate) async fn client_result(core: &Arc<Core>, session: &Arc<Session>, id: &str, text: &str, failed: bool) {
    let mut st = session.state.lock().await;
    let Some(seg) = st.speech.as_mut().filter(|seg| seg.is_recognizing()) else { return };
    let gen = seg.gen;
    let answered = seg.timing().map(|(_, wait)| wait);
    let Some(lane) = seg
        .multi
        .as_mut()
        .and_then(|multi| multi.lanes.iter_mut().find(|lane| lane.link.is_none() && lane.id == id && lane.state == LaneState::Recognizing))
    else {
        return;
    };
    if failed {
        log_failed_lane(id);
        lane.state = LaneState::Failed;
    } else if text.trim().is_empty() {
        lane.state = LaneState::NoSpeech;
        lane.answered = answered;
    } else {
        let corrected = core.gateway.correct_speech_exact(text);
        lane.text = corrected.text;
        lane.score = corrected.score;
        lane.state = LaneState::Ready;
        lane.answered = answered;
    }
    let ready = lane.state == LaneState::Ready;
    emit_lanes(&mut st);
    if ready {
        arm_straggler(core, session, &mut st, gen);
    }
    try_finish(core, session, &mut st, gen).await;
}

// ---------------------------------------------------------------------------
// Lane tasks
// ---------------------------------------------------------------------------

/// Polling for one lane: reads the draft while recording; after release, reads the final result or the failure.
async fn lane_task(
    core: Arc<Core>,
    session: Arc<Session>,
    gen: u64,
    index: usize,
    id: String,
    link: Link,
) {
    loop {
        let recognizing = {
            let st = session.state.lock().await;
            if !is_current(&st, gen) {
                return;
            }
            match st
                .speech
                .as_ref()
                .and_then(|seg| seg.multi.as_ref().map(|m| (seg.is_listening(), &m.lanes[index])))
            {
                Some((_, lane)) if lane.terminal() => return,
                Some((listening, _)) => !listening,
                None => return,
            }
        };
        let interval = if recognizing {
            POLL_INTERVAL
        } else {
            LISTEN_POLL
        };

        let handle = match core.gateway.speech_backend(&id) {
            Ok(handle) if handle.link() == link => handle,
            _ => {
                fail_lane(&core, &session, gen, index).await;
                return;
            }
        };
        let mut client = handle.client();
        let request = eng::SpeechPollRequest {
            session_id: session.id.clone(),
        };
        let reply = handle.call(client.speech_poll(request)).await;

        let mut st = session.state.lock().await;
        if !is_current(&st, gen) {
            return;
        }
        let outcome = match reply.map(|reply| reply.into_inner().outcome) {
            Ok(Some(speech_poll_response::Outcome::Result(result))) => {
                // Decision 0070: a result that names another recognition is a late answer of an earlier one. This lane is treated as failed (and cancelled when the segment ends);
                // the other engines carry on. Nothing of the text is logged.
                let expected = st.speech.as_ref().map_or("", |seg| seg.engine_utterance.as_str());
                if super::speech::belongs_to_other_utterance(expected, &result.utterance_id) {
                    eprintln!("pinshuo-gateway: speech result of another recognition dropped (engine {id})");
                    drop(st);
                    fail_lane(&core, &session, gen, index).await;
                    return;
                }
                result.state
            }
            _ => {
                drop(st);
                fail_lane(&core, &session, gen, index).await;
                return;
            }
        };
        let listening = st.speech.as_ref().is_some_and(Segment::is_listening);
        let timing = st.speech.as_ref().and_then(Segment::timing);
        let mut ready = false;
        if let Some(multi) = st.speech.as_mut().and_then(|seg| seg.multi.as_mut()) {
            let lane = &mut multi.lanes[index];
            match outcome {
                Some(speech_poll_result::State::Draft(draft)) => lane.text = draft.text,
                // Before release there is no final result or no-speech; if one arrives anyway, treat it as a draft or ignore it, so that one misbehaving engine does not end its lane early.
                Some(speech_poll_result::State::FinalResult(fin)) if listening => {
                    lane.text = fin.text
                }
                Some(speech_poll_result::State::FinalResult(fin)) => {
                    // The final text is replaced by the vocabulary and scored; drafts (the two branches above) keep the engine's text as-is. Here only exact replacement is done:
                    // fuzzy pronunciation matching has to wait until all lanes have arrived, and then uses the other lanes' texts for consensus protection (`try_finish`, decision 0036).
                    let corrected = core.gateway.correct_speech_exact(&fin.text);
                    lane.text = corrected.text;
                    lane.score = corrected.score;
                    lane.state = LaneState::Ready;
                    lane.answered = timing.map(|(_, wait)| wait);
                    ready = true;
                    // This lane is done: record the audio duration and the wait after release, each engine recording its own (decision 0034).
                    if let Some((audio, wait)) = timing {
                        handle.note_speech_segment(audio, wait);
                    }
                }
                Some(speech_poll_result::State::NoSpeech(_)) if !listening => {
                    lane.state = LaneState::NoSpeech;
                    lane.answered = timing.map(|(_, wait)| wait);
                }
                Some(speech_poll_result::State::NoSpeech(_))
                | Some(speech_poll_result::State::Pending(_)) => {}
                None => {
                    log_failed_lane(&id);
                    lane.state = LaneState::Failed;
                }
            }
        }
        emit_lanes(&mut st);
        if ready {
            // The final result has arrived: acknowledge this engine (so the service counts it and releases it), without holding the lock while waiting.
            drop(st);
            let acked = ack_lane(&core, &id, &session.id).await;
            st = session.state.lock().await;
            if !is_current(&st, gen) {
                return;
            }
            if acked {
                st.lane_cancel.remove(&id);
                st.speech_needs_cancel = !st.lane_cancel.is_empty();
            }
        }
        let state = st
            .speech
            .as_ref()
            .and_then(|seg| seg.multi.as_ref())
            .map(|multi| multi.lanes[index].state);
        if matches!(
            state,
            Some(LaneState::Ready | LaneState::NoSpeech | LaneState::Failed)
        ) {
            if state == Some(LaneState::NoSpeech) {
                // The engine has already ended its session on no speech.
                st.lane_cancel.remove(&id);
                st.speech_needs_cancel = !st.lane_cancel.is_empty();
            }
            if state == Some(LaneState::Ready) {
                arm_straggler(&core, &session, &mut st, gen);
            }
            try_finish(&core, &session, &mut st, gen).await;
            return;
        }
        drop(st);
        tokio::time::sleep(interval).await;
    }
}

/// After the first final result appears, give lanes that have not produced a result a time limit (`speech_straggler_wait_ms`); at the limit they are marked failed and then summarised,
/// so that one stuck engine does not drag the choice card out to the overall timeout. Set once only; does nothing if all lanes are terminal or none is configured.
fn arm_straggler(core: &Arc<Core>, session: &Arc<Session>, st: &mut SessionState, gen: u64) {
    let Some(wait) = core.gateway.config().gateway.speech_straggler_wait() else {
        return;
    };
    let Some(seg) = st
        .speech
        .as_mut()
        .filter(|seg| seg.is_recognizing())
    else {
        return;
    };
    let Some(multi) = seg.multi.as_mut() else {
        return;
    };
    if multi.straggler_armed || multi.lanes.iter().all(Lane::terminal) {
        return;
    }
    multi.straggler_armed = true;
    tokio::spawn(timeout_task(
        core.clone(),
        session.clone(),
        gen,
        Instant::now() + wait,
    ));
}

async fn fail_lane(core: &Arc<Core>, session: &Arc<Session>, gen: u64, index: usize) {
    let mut st = session.state.lock().await;
    if !is_current(&st, gen) {
        return;
    }
    if let Some(multi) = st.speech.as_mut().and_then(|seg| seg.multi.as_mut()) {
        log_failed_lane(&multi.lanes[index].id);
        multi.lanes[index].state = LaneState::Failed;
    }
    emit_lanes(&mut st);
    try_finish(core, session, &mut st, gen).await;
}

/// Engine id only: nothing the engine said is logged.
fn log_failed_lane(id: &str) {
    eprintln!("multi-engine speech: engine {id} failed while recognizing");
}

/// Acknowledge one engine's final result. It also counts as success if the engine no longer has this session.
async fn ack_lane(core: &Core, id: &str, session_id: &str) -> bool {
    let Ok(handle) = core.gateway.speech_backend(id) else {
        return false;
    };
    let mut client = handle.client();
    let request = eng::SpeechAckRequest {
        session_id: session_id.to_string(),
    };
    match handle
        .call(client.speech_ack(request))
        .await
        .map(|reply| reply.into_inner().outcome)
    {
        Ok(Some(speech_ack_response::Outcome::Result(()))) => true,
        Ok(Some(speech_ack_response::Outcome::Error(error))) => {
            error.code == ErrorCode::UnknownSession as i32
        }
        _ => false,
    }
}

/// Overall timeout after release: lanes with no terminal state yet are marked failed, and then summarised.
async fn timeout_task(core: Arc<Core>, session: Arc<Session>, gen: u64, deadline: Instant) {
    tokio::time::sleep_until(deadline).await;
    let mut st = session.state.lock().await;
    if !is_current(&st, gen) {
        return;
    }
    if !st.speech.as_ref().is_some_and(Segment::is_recognizing) {
        return;
    }
    let waited = st.speech.as_ref().and_then(Segment::timing).map_or(0, |(_, wait)| wait.as_millis());
    if let Some(multi) = st.speech.as_mut().and_then(|seg| seg.multi.as_mut()) {
        for lane in multi.lanes.iter_mut().filter(|lane| !lane.terminal()) {
            eprintln!("multi-engine speech: engine {} timed out, no answer {waited} ms after release", lane.id);
            lane.state = LaneState::Failed;
            lane.timed_out = true;
        }
    }
    emit_lanes(&mut st);
    try_finish(&core, &session, &mut st, gen).await;
}

// ---------------------------------------------------------------------------
// Summary and choice
// ---------------------------------------------------------------------------

/// Run fuzzy pronunciation matching on each lane's ready final text (decision 0036). `peers` is the text of the **other ready lanes** before this step (a snapshot is taken first,
/// so the result does not depend on the order of lanes): a window's spelling is left unchanged if more than half of the lanes agree on it. Returns which lanes were changed.
/// When the switch is off or the vocabulary has no usable rule, nothing is changed. Idempotent: calling it again does not change text already changed, and does not add the score again.
fn fuzzy_lanes(core: &Arc<Core>, st: &mut SessionState) -> bool {
    let Some(multi) = st.speech.as_mut().and_then(|seg| seg.multi.as_mut()) else {
        return false;
    };
    let snapshot: Vec<Option<String>> = multi
        .lanes
        .iter()
        .map(|lane| (lane.state == LaneState::Ready && !lane.text.trim().is_empty()).then(|| lane.text.clone()))
        .collect();
    let mut changed = false;
    for (i, lane) in multi.lanes.iter_mut().enumerate() {
        let Some(own) = &snapshot[i] else { continue };
        let peers: Vec<&str> = snapshot
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .filter_map(|(_, text)| text.as_deref())
            .collect();
        let fuzzy = core.gateway.fuzzy_speech(own, &peers);
        if fuzzy.replaced > 0 && fuzzy.text != *own {
            lane.text = fuzzy.text;
            lane.score += fuzzy.score;
            changed = true;
        }
    }
    changed
}

/// How long this utterance has taken so far (decision 0054): the key held, the wait since release, and when each lane answered. Built only for export, from values the Gateway already keeps.
/// Before release the wait is zero. For a single-engine segment (`multi` is None) the engine's answer time is the wait itself, filled in by the caller that knows the engine id.
pub(super) fn speech_timing(seg: &Segment) -> SpeechTiming {
    let (hold, wait) = seg.timing().unwrap_or_default();
    let answered = seg
        .multi
        .as_ref()
        .map(|multi| multi.lanes.iter().filter_map(|lane| Some((lane.id.clone(), lane.answered?))).collect())
        .unwrap_or_default();
    let mut voiceprint = super::decision_log::Voiceprint::default();
    if let Some((key, _)) = seg.multi.as_ref().and_then(|multi| multi.voiceprint.as_ref()) {
        voiceprint.key = key.clone();
    }
    SpeechTiming { hold, wait, answered, utterance_id: seg.utterance_id(), voiceprint }
}

/// The engines of this multi-engine segment that had not answered yet (decision 0053): used when the user cancels while recognition is still running.
/// Empty when the segment is not a multi-engine one.
pub(super) fn pending_engines(st: &SessionState) -> Vec<String> {
    st.speech
        .as_ref()
        .and_then(|seg| seg.multi.as_ref())
        .map(|multi| multi.lanes.iter().filter(|lane| !lane.terminal()).map(|lane| lane.id.clone()).collect())
        .unwrap_or_default()
}

/// The lanes that ended without text, and why (decision 0053): reported "heard nothing", failed, did not answer in time (decision 0054), or answered with blank text.
fn lane_misses(lanes: &[Lane]) -> Vec<(String, EngineMissReason)> {
    lanes
        .iter()
        .filter_map(|lane| {
            let reason = match lane.state {
                LaneState::NoSpeech => EngineMissReason::NoSpeech,
                LaneState::Failed if lane.timed_out => EngineMissReason::Timeout,
                LaneState::Failed => EngineMissReason::Failed,
                LaneState::Ready if lane.text.trim().is_empty() => EngineMissReason::Empty,
                _ => return None,
            };
            Some((lane.id.clone(), reason))
        })
        .collect()
}

/// After release, summarise once all lanes are terminal. Does nothing if they are not yet.
async fn try_finish(core: &Arc<Core>, session: &Arc<Session>, st: &mut SessionState, gen: u64) {
    if !is_current(st, gen) {
        return;
    }
    let wait_config = core.gateway.config().gateway.speech_choice_wait_ms;
    {
        let Some(seg) = st.speech.as_ref() else {
            return;
        };
        if !seg.is_recognizing() || seg.emitting {
            return;
        }
        let Some(multi) = seg.multi.as_ref() else {
            return;
        };
        if !multi.lanes.iter().all(Lane::terminal) {
            return;
        }
    }
    if let Some(seg) = st.speech.as_mut() {
        seg.enter(Stage::Merging);
    }
    // Every lane is now terminal: run fuzzy pronunciation matching on each lane's final text, with the other lanes' texts as consensus protection (decision 0036).
    if fuzzy_lanes(core, st) {
        emit_lanes(st);
    }
    let timing = st.speech.as_ref().map(speech_timing).unwrap_or_default();
    let (order, results, any_no_speech, record, misses) = {
        let Some(multi) = st.speech.as_ref().and_then(|seg| seg.multi.as_ref()) else {
            return;
        };
        // Auto-selection priority is the lane order of this segment (those chosen from the configuration order).
        let order: Vec<String> = multi.lanes.iter().map(|lane| lane.id.clone()).collect();
        let results: Vec<(String, String, u32)> = multi
            .lanes
            .iter()
            .filter(|lane| lane.state == LaneState::Ready && !lane.text.trim().is_empty())
            .map(|lane| (lane.id.clone(), lane.text.clone(), lane.score))
            .collect();
        // A lane that gave a result but has no text after normalization (only punctuation) is treated as not heard, not as a failure.
        let heard_nothing = multi
            .lanes
            .iter()
            .any(|lane| matches!(lane.state, LaneState::NoSpeech | LaneState::Ready));
        // Export (decision 0053): the engines that gave no text, and why. Only built when export is on.
        let misses = if core.export.is_some() { lane_misses(&multi.lanes) } else { Vec::new() };
        (order, results, heard_nothing, multi.record.clone(), misses)
    };
    // Each engine's vote weight (selection-rate history; equal weights when there is no history) is used only to break ties and to compute the uncertainty (decision 0032).
    let weights = speech_align::weights_from_record(&order, &record);
    let items = speech_merge::group_scored(&results);
    // Export (decision 0053): an utterance nobody could transcribe, or one that some engines missed. Recorded before the choice card; the card's own decision comes later.
    let miss_kind = match (items.is_empty(), any_no_speech, misses.is_empty()) {
        (true, true, _) => Some(SpeechMissKind::NoSpeech),
        (true, false, _) => Some(SpeechMissKind::AllFailed),
        (false, _, false) => Some(SpeechMissKind::Partial),
        (false, _, true) => None,
    };
    if let Some(kind) = miss_kind {
        taps::emit(core, &Edge::Missed { kind, timing: &timing, engines: &|| misses.clone() });
    }
    // Only the counts are recorded, not the recognized text: when investigating "double-click had no comparison to reopen", check whether this segment left a choice card.
    if !items.is_empty() {
        // Save each engine's raw results (one entry per lane), whether the merged result is one item or several; when only one lane has a result there is nothing to compare, so clear the earlier one.
        let raw = raw_items(&results);
        eprintln!(
            "multi-engine speech: summary of {} lanes with results, merged into {} items, {}",
            results.len(),
            items.len(),
            if raw.len() >= 2 { "saved each lane's raw results as the previous choice" } else { "only one lane, cleared the previous choice" }
        );
        *core.last_choice() = if raw.len() >= 2 {
            let (_, spots) = speech_merge::differences(&raw);
            let auto = speech_merge::auto_index_weighted(&items, &order, &weights);
            Some(LastChoice {
                selected: raw_position(&raw, &items[auto]),
                composed: String::new(),
                differences: spots as u32,
                items: raw,
                record: st
                    .speech
                    .as_ref()
                    .and_then(|seg| seg.multi.as_ref())
                    .map(|multi| multi.record.clone())
                    .unwrap_or_default(),
                timing: timing.clone(),
                decision_seq: None,
                translate: st.speech.as_ref().map(|seg| seg.translate.clone()).unwrap_or_default(),
                forks: Vec::new(),
            })
        } else {
            None
        };
    }
    match items.len() {
        0 => {
            if any_no_speech {
                send_event(st, session_event::Event::NoSpeech(pb::SpeechNoSpeech {}));
                super::speech::note_missed(st);
                end_segment(core, session, st, gen, None).await;
            } else {
                end_segment(core, session, st, gen, Some(Failure::speech_unavailable())).await;
            }
        }
        1 => {
            let text = items[0].text.clone();
            // Export (decision 0049): when the lanes agree, merge and commit directly; when only one lane has a result there is no comparison, so it is recorded as a single engine.
            let selection = if results.len() >= 2 { SpeechSelection::AutoAgreed } else { SpeechSelection::SingleEngine };
            let lanes = || results.iter().map(|(id, lane_text, _)| (id.clone(), lane_text.clone())).collect();
            let decision_seq = taps::emit_selected(core, selection, &text, &items[0].engine_ids, None, &timing, &lanes);
            emit_and_end(core, session, st, gen, text, decision_seq).await;
        }
        _ if st.dictation.is_some() => {
            // Continuous dictation (decision 0078): there is no card and no countdown; what the countdown would have picked is taken at once.
            let picked = &items[speech_merge::auto_index_weighted(&items, &order, &weights)];
            let lanes = || last_choice_lanes(core);
            let decision_seq = taps::emit_selected(core, SpeechSelection::AutoCountdown, &picked.text, &picked.engine_ids, None, &timing, &lanes);
            *core.last_choice() = None; // nothing to reopen: the sentence is already in the text
            emit_and_end(core, session, st, gen, picked.text.clone(), decision_seq).await;
        }
        _ => {
            let (chars, spots) = speech_merge::differences(&items);
            let auto = speech_merge::auto_index_weighted(&items, &order, &weights) as u32;
            let total = match wait_config {
                None => {
                    // The countdown varies with the entropy of undecided slots (decision 0032); when no slots can be aligned (only one lane has text, or the text is too long), fall back to the number of differing characters.
                    let started = Instant::now();
                    let aligned = speech_align::align(
                        &results
                            .iter()
                            .map(|(id, text, _)| speech_align::LaneText {
                                text,
                                weight: order.iter().position(|e| e == id).and_then(|i| weights.get(i)).copied().unwrap_or(1.0),
                            })
                            .collect::<Vec<_>>(),
                    );
                    eprintln!(
                        "multi-engine speech: aligned {} slots, {} undecided, uncertainty {:.2} bits, took {} microseconds",
                        aligned.slots.len(),
                        aligned.open_slots().len(),
                        aligned.uncertainty_bits(),
                        started.elapsed().as_micros()
                    );
                    let wait = if aligned.slots.is_empty() { speech_merge::wait_for(chars) } else { speech_align::wait_for_bits(aligned.uncertainty_bits()) };
                    // Majority agreement: most engines already agree, so the countdown is shortened (decision 0027); moving the highlight with an arrow key still stops it.
                    Some(if speech_merge::has_majority(&items) { wait.min(speech_merge::MAJORITY_WAIT) } else { wait })
                }
                Some(0) => None,
                Some(ms) => Some(Duration::from_millis(ms)),
            };
            st.choice_seq += 1;
            let choice = Choice {
                id: st.choice_seq,
                items,
                highlight: auto,
                auto_index: auto,
                differences: spots as u32,
                total: total.unwrap_or_default(),
                deadline: total.map(|total| Instant::now() + total),
                shown_at: Instant::now(),
                translate: st.speech.as_ref().map(|seg| seg.translate.clone()).unwrap_or_default(),
                can_translate: can_translate(core),
                composed: String::new(),
                voice_votes: Vec::new(),
                fork_model: core.corpus.fork_model(),
            };
            let deadline = choice.deadline;
            let choice_id = choice.id;
            let mut encoding = None;
            if let Some(seg) = st.speech.as_mut().filter(|seg| seg.gen == gen) {
                seg.enter(Stage::Selecting);
                if let Some(multi) = seg.multi.as_mut() {
                    multi.choice = Some(choice);
                    encoding = multi.voiceprint.as_mut().and_then(|(key, task)| Some((key.clone(), task.take()?)));
                }
            }
            if !emit_choice(st) {
                end_segment(core, session, st, gen, None).await;
                return;
            }
            if let Some((key, encoding)) = encoding {
                tokio::spawn(voiceprint_task(core.clone(), session.clone(), gen, choice_id, key, encoding));
            }
            if let Some(deadline) = deadline {
                tokio::spawn(countdown_task(
                    core.clone(),
                    session.clone(),
                    gen,
                    choice_id,
                    deadline,
                ));
            }
        }
    }
}

/// Asks the voiceprint service about the card just shown, and shows the card again with what it said (decision 0092). The card never waits
/// for it. How long it took, whether that was too late to show, and what was measured go with the utterance's decision; the time also into the log.
async fn voiceprint_task(
    core: Arc<Core>,
    session: Arc<Session>,
    gen: u64,
    choice_id: u64,
    key: String,
    encoding: tokio::task::JoinHandle<bool>,
) {
    let Some(socket) = core.gateway.config().gateway.speech_voiceprint_socket.clone() else {
        return;
    };
    let lanes = last_choice_lanes(&core);
    let started = Instant::now();
    let answer = tokio::time::timeout(VOICEPRINT_RECORD_WAIT, async {
        match encoding.await {
            Ok(true) => voiceprint::vote(&socket, &key, &lanes).await,
            _ => None,
        }
    })
    .await
    .ok()
    .flatten();
    let took = started.elapsed();
    let late = took > VOICEPRINT_WAIT;
    match &answer {
        Some(answer) => eprintln!(
            "multi-engine speech: voiceprint voted at {} of {} places in {} ms{}",
            answer.votes.len(),
            answer.forks.len(),
            took.as_millis(),
            if late { ", too late to show" } else { "" }
        ),
        None => eprintln!("multi-engine speech: voiceprint did not answer ({} ms)", took.as_millis()),
    }
    let mut st = session.state.lock().await;
    if !is_current(&st, gen) || matches!(&st.speech, Some(seg) if seg.emitting) {
        return;
    }
    let Some(choice) = st.speech.as_mut().and_then(|seg| seg.multi.as_mut()).and_then(|multi| multi.choice.as_mut()).filter(|c| c.id == choice_id)
    else {
        return;
    };
    if let Some(last) = core.last_choice().as_mut() {
        last.timing.voiceprint.took = took;
        last.timing.voiceprint.timed_out = late || answer.is_none();
        last.timing.voiceprint.forks = answer.as_ref().map(|answer| answer.forks.clone()).unwrap_or_default();
    }
    let Some(answer) = answer.filter(|_| !late) else {
        return;
    };
    choice.voice_votes = answer
        .votes
        .into_iter()
        .filter_map(|vote| {
            let item = choice.items.iter().position(|item| item.engine_ids.contains(&vote.engine))?;
            // A vote is placed in the text of the lane that cast it; an item of several lanes shows one of their texts, alike but for punctuation.
            Some(pb::VoiceVote { item: item as u32, start: vote.start, len: vote.len })
        })
        .collect();
    if !choice.voice_votes.is_empty() {
        emit_choice(&st);
    }
}

/// Countdown expiry: if the user has not touched it (the deadline has not been cleared), auto-select the item at auto_index.
async fn countdown_task(
    core: Arc<Core>,
    session: Arc<Session>,
    gen: u64,
    choice_id: u64,
    deadline: Instant,
) {
    tokio::time::sleep_until(deadline).await;
    let mut st = session.state.lock().await;
    // While the text of an earlier confirm is still being finalized the segment is current but spoken for (decision 0066).
    if !is_current(&st, gen) || matches!(&st.speech, Some(seg) if seg.emitting) {
        return;
    }
    let (text, engines, shown_for) = match st
        .speech
        .as_ref()
        .and_then(|seg| seg.multi.as_ref())
        .and_then(|multi| multi.choice.as_ref())
    {
        Some(choice) if choice.id == choice_id && choice.deadline == Some(deadline) => {
            let picked = &choice.items[choice.auto_index as usize];
            (picked.text.clone(), picked.engine_ids.clone(), choice.shown_at.elapsed())
        }
        _ => return,
    };
    let timing = last_choice_timing(&core);
    let lanes = || last_choice_lanes(&core);
    let decision_seq =
        taps::emit_selected(&core, SpeechSelection::AutoCountdown, &text, &engines, Some(shown_for), &timing, &lanes);
    // In the saved choice `selected` starts as the auto-selected lane, so choosing it on countdown needs no change.
    emit_and_end(&core, &session, &mut st, gen, text, decision_seq).await;
}

/// Longest sentence a CONFIRM may carry, in bytes.
const MAX_COMPOSED_BYTES: usize = 16 * 1024;

/// What a CONFIRM with its own sentence (decision 0088) refers to: the item that reads exactly like it, or else `index` plus the sentence itself.
/// Without a sentence (and for MOVE) it is just `index`.
fn composed_choice(items: &[Item], index: usize, request: &pb::SpeechChooseRequest) -> Result<(usize, Option<String>), Failure> {
    if request.action != ChooseAction::Confirm as i32 || request.text.is_empty() {
        return Ok((index, None));
    }
    if request.text.len() > MAX_COMPOSED_BYTES || request.text.chars().any(|c| c.is_control() && c != '\n') {
        return Err(Failure::invalid_request("组合出的文字不合法"));
    }
    Ok(match items.iter().position(|item| item.text == request.text) {
        Some(same) => (same, None),
        None => (index, Some(request.text.clone())),
    })
}

/// SpeechChoose: move the highlight (stops the countdown) or confirm an item.
pub(crate) async fn choose(
    core: &Arc<Core>,
    session: &Arc<Session>,
    request: &pb::SpeechChooseRequest,
) -> Result<(), Failure> {
    let mut st = session.state.lock().await;
    if st.closed {
        return Err(Failure::unknown_session());
    }
    if request.action == ChooseAction::PickLane as i32 {
        return pick_lane(core, session, &mut st, &request.engine_id).await;
    }
    if st.speech.is_none() && st.reopened.is_some() {
        return choose_reopened(core, session, &mut st, request);
    }
    let Some(seg) = st.speech.as_mut().filter(|seg| !seg.emitting) else {
        return Err(Failure::unknown_session());
    };
    let gen = seg.gen;
    let Some(choice) = seg.multi.as_mut().and_then(|multi| multi.choice.as_mut()) else {
        return Err(Failure::unknown_session());
    };
    if choice.id != request.choice_id {
        return Err(Failure::unknown_session());
    }
    let index = request.index as usize;
    if index >= choice.items.len() {
        return Err(Failure::invalid_request("选择的序号超出范围"));
    }
    let (index, composed) = composed_choice(&choice.items, index, request)?;
    match ChooseAction::try_from(request.action).unwrap_or(ChooseAction::Unspecified) {
        ChooseAction::Move => {
            choice.highlight = request.index;
            choice.deadline = None;
            emit_choice(&st);
            Ok(())
        }
        ChooseAction::Confirm => {
            // A sentence put together from several items (decision 0088) belongs to no engine as a whole: it is committed and labelled as confirmed with no engine; the pick rates are scored per place below.
            let mixed = composed.is_some();
            let text = composed.unwrap_or_else(|| choice.items[index].text.clone());
            let mut picked = choice.items[index].clone();
            if mixed {
                picked.engine_ids.clear();
            }
            // Export (decision 0049): the person confirmed; this is a trusted label.
            if let Some(last) = core.last_choice().as_mut() {
                last.forks = fork_marks(request);
            }
            let timing = last_choice_timing(core);
            keep_confirmed_audio(core, &timing.utterance_id);
            let lanes = || last_choice_lanes(core);
            let decision_seq = taps::emit_selected(
                core,
                SpeechSelection::HumanConfirm,
                &text,
                &picked.engine_ids,
                Some(choice.shown_at.elapsed()),
                &timing,
                &lanes,
            );
            // The person confirmed: score every engine on this card against what is committed (counts only, not text). This goes to a blocking thread, and is not waited for.
            let history = core.history.clone();
            let (committed, items) = (text.clone(), choice.items.clone());
            std::mem::drop(tokio::task::spawn_blocking(move || history.append_pick(&speech_history::score(&committed, &items))));
            // Evaluation corpus (decision 0032, off by default): written by the corpus tap from the `Selected` edge above (each engine's own result plus the item the person picked).
            if let Some(last) = core.last_choice().as_mut() {
                if !mixed {
                    last.selected = raw_position(&last.items, &picked);
                }
                last.composed = if mixed { text.clone() } else { String::new() };
            }
            // Decision 0090: the person switched translation on or off on the card, for this sentence only.
            if let (Some(sent), Some(seg)) = (request.translate.as_deref(), st.speech.as_mut()) {
                seg.translate = super::speech::direction_code(sent);
            }
            emit_and_end(core, session, &mut st, gen, text, decision_seq).await;
            Ok(())
        }
        ChooseAction::Unspecified => Err(Failure::invalid_request("没有指定选择动作")),
        ChooseAction::PickLane => unreachable!("PICK_LANE is already handled above"),
    }
}

/// SpeechChoose (PICK_LANE): while recognition is still in progress (recording, or waiting for results, and the choice card has not appeared yet), the user taps one lane.
/// Select this lane's text at this moment at once (final text as-is, a draft replaced by the vocabulary), push SpeechFinal and end this segment;
/// `end_segment` cancels the other lanes, and recording stops with them. Not counted in the selection-rate record: a draft is not final text and must not be counted alongside a person's choice on the card.
async fn pick_lane(
    core: &Arc<Core>,
    session: &Arc<Session>,
    st: &mut SessionState,
    engine_id: &str,
) -> Result<(), Failure> {
    let Some(seg) = st.speech.as_ref() else {
        return Err(Failure::unknown_session());
    };
    if !(seg.is_listening() || seg.is_recognizing()) || seg.emitting {
        return Err(Failure::unknown_session());
    }
    let gen = seg.gen;
    let Some(multi) = seg.multi.as_ref() else {
        return Err(Failure::unknown_session());
    };
    let Some(lane) = multi.lanes.iter().find(|lane| lane.id == engine_id) else {
        return Err(Failure::invalid_request("没有这一路通道"));
    };
    if !matches!(
        lane.state,
        LaneState::Listening | LaneState::Recognizing | LaneState::Ready
    ) || lane.text.trim().is_empty()
    {
        return Err(Failure::invalid_request("这一路还没有文字"));
    }
    // Other lanes' current text (drafts count too) is used as the reference for consensus protection in fuzzy pronunciation matching (decision 0036). Lanes already ready have had exact replacement done,
    // lanes not yet ready have their drafts replaced by the vocabulary first; in both cases fuzzy matching is idempotent.
    let peers: Vec<&str> = multi
        .lanes
        .iter()
        .filter(|other| other.id != engine_id && !other.text.trim().is_empty())
        .map(|other| other.text.as_str())
        .collect();
    let base = if lane.state == LaneState::Ready {
        lane.text.clone()
    } else {
        core.gateway.correct_speech_exact(&lane.text).text
    };
    let text = core.gateway.fuzzy_speech(&base, &peers).text;
    // Export (decision 0049): a lane was tapped while recognition was in progress; selected at once.
    let timing = st.speech.as_ref().map(speech_timing).unwrap_or_default();
    let lanes = || multi.lanes.iter().filter(|l| !l.text.trim().is_empty()).map(|l| (l.id.clone(), l.text.clone())).collect();
    let engines = [engine_id.to_string()];
    let decision_seq = taps::emit_selected(core, SpeechSelection::PickLane, &text, &engines, None, &timing, &lanes);
    emit_and_end(core, session, st, gen, text, decision_seq).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

/// Push the full snapshot of the lanes. If the content is the same as last time, it is not pushed. Returns whether it was pushed.
fn emit_lanes(st: &mut SessionState) -> bool {
    let snapshot: Vec<(String, i32, String)> =
        match st.speech.as_ref().and_then(|seg| seg.multi.as_ref()) {
            Some(multi) => multi
                .lanes
                .iter()
                .map(|lane| (lane.id.clone(), lane.state as i32, lane.text.clone()))
                .collect(),
            None => return false,
        };
    let Some(multi) = st.speech.as_mut().and_then(|seg| seg.multi.as_mut()) else {
        return false;
    };
    if multi.last_lanes.as_ref() == Some(&snapshot) {
        return false;
    }
    let lanes = snapshot
        .iter()
        .map(|(engine_id, state, text)| pb::SpeechLane {
            engine_id: engine_id.clone(),
            state: *state,
            text: text.clone(),
        })
        .collect();
    multi.last_lanes = Some(snapshot);
    let record = multi.record.clone();
    send_event(
        st,
        session_event::Event::SpeechLanes(pb::SpeechLanes { lanes, record }),
    )
}

/// Event content for one choice card given to the frontend: highlight, remaining countdown, selection-rate record.
fn choice_event(choice: &Choice, record: Vec<pb::EngineRecord>) -> pb::SpeechChoice {
    let remaining = choice
        .deadline
        .map(|deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u32
        })
        .unwrap_or(0);
    pb::SpeechChoice {
        choice_id: choice.id,
        items: choice
            .items
            .iter()
            .map(|item| pb::SpeechChoiceItem {
                engine_ids: item.engine_ids.clone(),
                text: item.text.clone(),
            })
            .collect(),
        highlight: choice.highlight,
        auto_index: choice.auto_index,
        countdown_ms: remaining,
        countdown_total_ms: if choice.deadline.is_some() {
            choice.total.as_millis() as u32
        } else {
            0
        },
        differences: choice.differences,
        record,
        translate: choice.translate.clone(),
        can_translate: choice.can_translate,
        composed: choice.composed.clone(),
        voice_votes: choice.voice_votes.clone(),
        fork_model: choice.fork_model.clone(),
    }
}

/// Push the current choice (highlight, remaining countdown).
fn emit_choice(st: &SessionState) -> bool {
    let Some(seg) = st.speech.as_ref() else {
        return false;
    };
    let Some(multi) = seg.multi.as_ref() else {
        return false;
    };
    let Some(choice) = multi.choice.as_ref() else {
        return false;
    };
    send_event(
        st,
        session_event::Event::SpeechChoice(choice_event(choice, multi.record.clone())),
    )
}

// ---------------------------------------------------------------------------
// Reopen the previous choice (SpeechReopenChoice)
// ---------------------------------------------------------------------------

/// SpeechReopenChoice: push the previous choice saved by the Gateway to the frontend as a new choice card.
///
/// Check first, then act: no saved choice, the pinyin composition is not empty, or there is no event stream are all errors straight away, and an in-progress speech segment is not touched.
/// Afterwards the in-progress speech segment is ended (the one opened by the first tap of a double-click; `end_segment` pushes ENDED and cancels each engine), then SpeechChoice is pushed,
/// so the frontend always sees ENDED before SpeechChoice. A reopened choice card has no countdown; the highlight is on the item selected last time.
pub(crate) async fn reopen(core: &Arc<Core>, session: &Arc<Session>) -> Result<(), Failure> {
    let mut st = super::pinyin::live(core, session).await?;
    if !has_open_stream(&st) {
        return Err(Failure::speech_needs_event_stream());
    }
    if st.composition.is_some() {
        return Err(Failure::pinyin_composing());
    }
    let last = core.last_choice().clone();
    eprintln!("multi-engine speech: reopening the previous choice, {}", if last.is_some() { "present" } else { "no saved choice" });
    let Some(last) = last else {
        return Err(Failure::no_previous_choice());
    };
    if let Some(gen) = st.speech.as_ref().map(|seg| seg.gen) {
        end_segment(core, session, &mut st, gen, None).await;
    }
    st.choice_seq += 1;
    let selected = last.selected.min(last.items.len().saturating_sub(1) as u32);
    let choice = Choice {
        id: st.choice_seq,
        items: last.items,
        highlight: selected,
        auto_index: selected,
        differences: last.differences,
        total: Duration::ZERO,
        deadline: None,
        shown_at: Instant::now(),
        translate: last.translate,
        can_translate: can_translate(core),
        composed: last.composed,
        voice_votes: Vec::new(),
        fork_model: core.corpus.fork_model(),
    };
    let event = choice_event(&choice, last.record);
    st.reopened = Some(choice);
    if !send_event(&st, session_event::Event::SpeechChoice(event)) {
        st.reopened = None;
        return Err(Failure::speech_needs_event_stream());
    }
    Ok(())
}

/// SpeechChoose on a reopened choice card: MOVE moves the highlight, CONFIRM pushes the selected text out as SpeechFinal and then pushes ENDED.
/// It does not write a selection-rate record (the first choice for the same speech may already have been recorded). It changes only `last_choice.selected`, so the highlight is on this item the next time it is reopened.
fn choose_reopened(core: &Arc<Core>, session: &Arc<Session>, st: &mut SessionState, request: &pb::SpeechChooseRequest) -> Result<(), Failure> {
    let Some(choice) = st.reopened.as_mut() else {
        return Err(Failure::unknown_session());
    };
    if choice.id != request.choice_id {
        return Err(Failure::unknown_session());
    }
    let index = request.index as usize;
    if index >= choice.items.len() {
        return Err(Failure::invalid_request("选择的序号超出范围"));
    }
    let (index, composed) = composed_choice(&choice.items, index, request)?;
    match ChooseAction::try_from(request.action).unwrap_or(ChooseAction::Unspecified) {
        ChooseAction::Move => {
            choice.highlight = request.index;
            let record = core
                .last_choice()
                .as_ref()
                .map(|last| last.record.clone())
                .unwrap_or_default();
            let event = choice_event(st.reopened.as_ref().expect("checked above"), record);
            send_event(st, session_event::Event::SpeechChoice(event));
            Ok(())
        }
        ChooseAction::Confirm => {
            let mixed = composed.is_some();
            let text = composed.unwrap_or_else(|| choice.items[index].text.clone());
            let engines = if mixed { Vec::new() } else { choice.items[index].engine_ids.clone() };
            st.reopened = None;
            let (target, translate) = {
                let mut guard = core.last_choice();
                match guard.as_mut() {
                    Some(last) => {
                        if !mixed {
                            last.selected = index as u32;
                        }
                        last.composed = if mixed { text.clone() } else { String::new() };
                        (last.decision_seq, last.translate.clone())
                    }
                    None => (None, String::new()),
                }
            };
            keep_confirmed_audio(core, &last_choice_timing(core).utterance_id);
            // Export (decision 0049): after reopening, a changed choice (or a re-confirmation) records a correction pointing back to this speech's original decision.
            taps::emit(core, &Edge::Rechosen { target, text: &text, engines: &engines });
            let translate = request.translate.as_deref().map(super::speech::direction_code).unwrap_or(translate);
            // With a finalizer wired the push and the end phase come later, off the lock (decision 0066).
            let Err(fallback) = defer_reopened(core, session, st, text, translate) else {
                return Ok(());
            };
            send_final(core, st, fallback.text, None, fallback.translation);
            emit_phase(st, SpeechPhase::Ended);
            Ok(())
        }
        ChooseAction::Unspecified => Err(Failure::invalid_request("没有指定选择动作")),
        // Lanes only exist while recognition is in progress; they are not on a reopened choice card.
        ChooseAction::PickLane => Err(Failure::unknown_session()),
    }
}

// ---------------------------------------------------------------------------
// Input level
// ---------------------------------------------------------------------------

/// While recording, read the input level from the first engine that declares a level, and push when it changes noticeably. Best effort; a failure only ends the task.
async fn level_task(core: Arc<Core>, session: Arc<Session>, gen: u64, id: String, link: Link) {
    let mut last_sent: Option<f32> = None;
    loop {
        {
            let st = session.state.lock().await;
            let listening = matches!(&st.speech, Some(seg) if seg.gen == gen && seg.is_listening())
                && !st.closed;
            if !listening {
                return;
            }
        }
        let Ok(handle) = core.gateway.speech_backend(&id) else {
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

// ---------------------------------------------------------------------------
// Wrap-up: cancel per engine
// ---------------------------------------------------------------------------

/// Cancel on every engine that may still hold this session. Those that succeed, or that report the session does not exist, are removed from `lane_cancel`;
/// the rest stay, and are retried before the next call. `wait` is the limit on waiting for an engine to be reachable (wrap-up uses [`BACKEND_WAIT`], retries use 0).
pub(crate) async fn release_lanes(
    core: &Core,
    session_id: &str,
    st: &mut SessionState,
    wait: Duration,
) {
    let ids: Vec<String> = st.lane_cancel.iter().cloned().collect();
    let done = join_all(ids.iter().map(|id| cancel_lane(core, id, session_id, wait))).await;
    for (id, ok) in ids.iter().zip(done) {
        if ok {
            st.lane_cancel.remove(id);
        }
    }
    st.speech_needs_cancel = !st.lane_cancel.is_empty();
}

/// Orphan retry: the session is released, and only cancels on engines that did not finish remain. Those that succeed are removed from `lanes`. Returns whether all are done.
pub(crate) async fn cancel_orphan(core: &Core, orphan: &mut Orphan) -> bool {
    let ids = orphan.lanes.clone();
    let done = join_all(
        ids.iter()
            .map(|id| cancel_lane(core, id, &orphan.id, Duration::ZERO)),
    )
    .await;
    let remaining: Vec<String> = ids
        .into_iter()
        .zip(done)
        .filter(|(_, ok)| !ok)
        .map(|(id, _)| id)
        .collect();
    orphan.lanes = remaining;
    orphan.lanes.is_empty()
}

async fn cancel_lane(core: &Core, id: &str, session_id: &str, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        let handle: Result<BackendHandle, _> = core.gateway.speech_backend(id);
        match handle {
            Ok(handle) => match cancel_with(handle, session_id).await {
                Ok(()) => return true,
                Err(CancelError::Unreachable) if Instant::now() < deadline => {
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
                Err(_) => return false,
            },
            Err(_) if Instant::now() < deadline => tokio::time::sleep(POLL_INTERVAL).await,
            Err(_) => return false,
        }
    }
}

/// Take the engines to cancel as a set (recorded as orphans when the session is released).
pub(crate) fn take_pending(st: &mut SessionState) -> Vec<String> {
    let pending: BTreeSet<String> = std::mem::take(&mut st.lane_cancel);
    pending.into_iter().collect()
}

#[cfg(test)]
mod started_tests {
    use super::*;

    #[test]
    fn a_frontend_lane_gets_a_selection_rate_cell_and_a_failed_press_does_not() {
        let own = Lane { state: LaneState::Listening, ..Lane::failed("apple") };
        assert_eq!(started_ids(&[Lane::failed("down"), own]), ["apple"]);
    }
}
