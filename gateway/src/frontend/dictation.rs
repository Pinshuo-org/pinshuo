//! Continuous dictation (decision 0078): one long capture, cut into sentences at pauses ([`crate::vad`]), each sentence run through the ordinary speech segment, one after another, until it is switched off.
//!
//! - `SpeechPress` with `continuous` starts it; `SpeechRelease` switches it off (what was said is still recognised and pushed, then ENDED); `SpeechCancel` drops it.
//! - A session runs one segment at a time and so does an engine. While one sentence is being recognised the next is already being heard, and waits in its own buffer: nothing said is skipped.
//! - Only engines that declare `audio-input` take part: an engine that reads the microphone itself would miss the start of every sentence that had to wait.
//! - The phases, misses and choice cards of the sentences are not pushed (`speech::send_event`); `SpeechDictation` reports the state. Text arrives as one `SpeechFinal` per sentence, in order.
//! - Privacy: audio stays in memory (retention of decision 0056 applies per sentence, as for any utterance); silence never reaches an engine; only counts are logged.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::time::Instant;

use pinshuo_proto::client::{self as pb, session_event, SpeechPhase};

use crate::audio::{AudioBuffer, AudioConfig, Capture, Read, SegmentAudio, BYTES_PER_SECOND};
use crate::retain::{Marker, Utterance};
use crate::vad::{Vad, VadConfig, VadEvent};
use crate::Capability;

use super::error::Failure;
use super::pinyin;
use super::session::{Core, Session};
use super::speech::{self, emit_phase, has_open_stream, send_event};
use super::taps;

/// How often captured audio is looked at.
const TICK: Duration = Duration::from_millis(30);
/// A sentence is cut here when there is no pause: engines take a limited length per utterance.
const MAX_SENTENCE_MS: u64 = 30_000;
/// Sentences waiting to be recognised beyond this are dropped, oldest first (engines stuck or far too slow).
const MAX_WAITING: usize = 20;
/// A sentence whose engines refused to start is tried again this many times, [`RETRY_AFTER`] apart.
const START_TRIES: u32 = 5;
const RETRY_AFTER: Duration = Duration::from_millis(300);
/// Level changes smaller than this are not pushed.
const LEVEL_STEP: f32 = 0.05;

/// The part of a dictation the session state holds; the rest lives in its task.
#[derive(Debug)]
pub(crate) struct Dictation {
    id: u64,
    /// Switched off: stop capturing, recognise what is left, then end.
    pub stopping: bool,
    lost: AtomicU32,
}

impl Dictation {
    pub(crate) fn note_lost(&self) {
        self.lost.fetch_add(1, Ordering::Relaxed);
    }
}

/// The engines a dictation can use: those that take pushed audio. With several configured engines, their ids; with the single routed engine (no `speech_engines` list), `Single`.
enum Engines {
    None,
    Single,
    Several(Vec<String>),
}

fn audio_engines(core: &Core) -> Engines {
    let all = core.gateway.engine_list(Capability::Speech);
    if all.len() >= 2 {
        let usable: Vec<String> = all.into_iter().filter(|id| core.gateway.audio_input_declared_by(id)).collect();
        if usable.is_empty() { Engines::None } else { Engines::Several(usable) }
    } else if core.gateway.audio_input_declared() {
        Engines::Single
    } else {
        Engines::None
    }
}

pub(crate) async fn start(core: &Arc<Core>, session: &Arc<Session>, prefer: &[String], field_kind: i32, translate: &str) -> Result<(), Failure> {
    if field_kind == pb::InputFieldKind::Sensitive as i32 {
        return Err(Failure::speech_not_allowed());
    }
    let mut st = pinyin::live(core, session).await?;
    if st.speech.is_some() || st.dictation.is_some() {
        return Err(Failure::speech_in_progress());
    }
    if !has_open_stream(&st) {
        return Err(Failure::speech_needs_event_stream());
    }
    if st.composition.is_some() {
        return Err(Failure::pinyin_composing());
    }
    if matches!(audio_engines(core), Engines::None) {
        eprintln!("pinshuo-gateway: dictation refused: no speech engine takes pushed audio (audio-input)");
        return Err(Failure::speech_unavailable());
    }
    let audio = AudioConfig::from_gateway(&core.gateway.config().gateway);
    let capture = Capture::start(&audio).map_err(|reason| {
        eprintln!("pinshuo-gateway: speech audio capture unavailable: {reason}");
        Failure::speech_unavailable()
    })?;
    st.reopened = None;
    st.reopen_emit = None;
    st.speech_gen += 1;
    let id = st.speech_gen;
    st.dictation = Some(Dictation { id, stopping: false, lost: AtomicU32::new(0) });
    // Sent past the filter of `send_event`: these two are the dictation's own.
    let started = st.events.as_ref().is_some_and(|tx| tx.send(session_event::Event::SpeechPhase(SpeechPhase::Listening as i32)).is_ok());
    if !started {
        st.dictation = None;
        return Err(Failure::speech_needs_event_stream());
    }
    send_event(&st, session_event::Event::Dictation(pb::SpeechDictation::default()));
    let max_sentence = MAX_SENTENCE_MS.min((audio.max_bytes / BYTES_PER_SECOND) as u64 * 1000);
    let pause_ms = core.gateway.config().gateway.speech_dictation_pause_ms;
    let worker = Worker {
        core: core.clone(),
        session: session.clone(),
        id,
        prefer: prefer.to_vec(),
        translate: translate.to_string(),
        audio,
        vad: Vad::new(VadConfig { pause_ms, max_sentence_ms: max_sentence }),
        cursor: 0,
        live: None,
        marker: None,
        waiting: VecDeque::new(),
        active: None,
        tries: 0,
        not_before: Instant::now(),
        sent: pb::SpeechDictation::default(),
        level: 0.0,
    };
    tokio::spawn(worker.run(capture));
    eprintln!("pinshuo-gateway: dictation started");
    Ok(())
}

struct Worker {
    core: Arc<Core>,
    session: Arc<Session>,
    id: u64,
    prefer: Vec<String>,
    translate: String,
    audio: AudioConfig,
    vad: Vad,
    cursor: u64,
    /// The sentence being spoken: still growing, and either waiting or already at the engines.
    live: Option<Arc<AudioBuffer>>,
    /// Decision 0082: says in the retention store that a sentence is being spoken. Here the capture runs all the time, so it is the pauses that bound it, not the capture.
    marker: Option<Marker>,
    /// Sentences not yet given to the engines, oldest first.
    waiting: VecDeque<Arc<AudioBuffer>>,
    /// The sentence at the engines, and its segment number.
    active: Option<(u64, Arc<AudioBuffer>)>,
    tries: u32,
    not_before: Instant,
    sent: pb::SpeechDictation,
    level: f32,
}

impl Worker {
    async fn run(mut self, capture: Capture) {
        let mut capture = Some(capture);
        let mut heard = 0u32;
        let mut source = capture.as_ref().map(|c| c.buffer.clone());
        loop {
            tokio::time::sleep(TICK).await;
            let stopping = {
                let st = self.session.state.lock().await;
                match &st.dictation {
                    Some(d) if d.id == self.id && !st.closed => d.stopping,
                    _ => break, // cancelled, the session closed, or the event stream dropped
                }
            };
            let mut events = Vec::new();
            if stopping {
                if let Some(capture) = capture.take() {
                    capture.stop().await;
                    self.read(&capture.buffer, &mut events);
                    self.vad.flush(&mut events);
                    source = None;
                }
            }
            if let Some(source) = &source {
                self.read(source, &mut events);
            }
            for event in events {
                match event {
                    VadEvent::Start => {
                        heard += 1;
                        let buffer = AudioBuffer::new(self.audio.max_bytes);
                        self.live = Some(buffer.clone());
                        self.waiting.push_back(buffer);
                        self.marker = self
                            .audio
                            .retain
                            .as_ref()
                            .filter(|_| taps::retention_enabled(&self.core))
                            .and_then(|config| Marker::create(config, &Utterance::new(SystemTime::now())));
                    }
                    VadEvent::Audio(pcm) => {
                        if let Some(live) = &self.live {
                            live.push(&pcm);
                        }
                    }
                    VadEvent::End => {
                        if let Some(live) = self.live.take() {
                            live.finish();
                        }
                        self.marker = None;
                    }
                }
            }
            self.drive().await;
            if !self.report(capture.as_ref()).await {
                break;
            }
            if stopping && self.waiting.is_empty() && self.active.is_none() && self.finish().await {
                break;
            }
        }
        eprintln!("pinshuo-gateway: dictation ended, {heard} sentences heard");
    }

    fn read(&mut self, source: &AudioBuffer, events: &mut Vec<VadEvent>) {
        while let Read::Chunk { offset, pcm } = source.read(self.cursor, 3200) {
            self.cursor = offset + pcm.len() as u64;
            self.vad.push(&pcm, events);
        }
    }

    /// Gives the next sentence to the engines when they are free, and releases the one they have once it is complete.
    async fn drive(&mut self) {
        while self.waiting.len() > MAX_WAITING {
            self.waiting.pop_front();
            self.note_lost().await;
        }
        let (core, session) = (self.core.clone(), self.session.clone());
        let release = {
            let mut st = session.state.lock().await;
            if st.closed || !st.dictation.as_ref().is_some_and(|d| d.id == self.id) {
                return;
            }
            if let Some((gen, _)) = &self.active {
                if !speech::is_current(&st, *gen) {
                    self.active = None; // its text is out, or it failed and was counted
                }
            }
            if self.active.is_none() && Instant::now() >= self.not_before {
                if let Some(buffer) = self.waiting.pop_front() {
                    let fed = SegmentAudio::fed(&self.audio, buffer.clone());
                    let started = match audio_engines(&core) {
                        Engines::None => Err(Failure::speech_unavailable()),
                        Engines::Several(engines) => {
                            let translate = speech::direction_code(&self.translate);
                            super::speech_multi::press(&core, &session, &mut st, &self.prefer, engines, translate, Some(fed), &[]).await
                        }
                        Engines::Single => speech::begin_single(&core, &session, &mut st, &self.translate, Some(fed)).await,
                    };
                    match started {
                        Ok(()) => {
                            self.tries = 0;
                            self.active = st.speech.as_ref().map(|seg| (seg.gen, buffer));
                        }
                        Err(_) if self.tries + 1 < START_TRIES => {
                            self.tries += 1;
                            self.not_before = Instant::now() + RETRY_AFTER;
                            self.waiting.push_front(buffer);
                        }
                        Err(_) => {
                            self.tries = 0;
                            if let Some(d) = &st.dictation {
                                d.note_lost();
                            }
                        }
                    }
                }
            }
            match &self.active {
                Some((gen, buffer)) => buffer.is_finished() && st.speech.as_ref().is_some_and(|seg| seg.gen == *gen && seg.is_listening()),
                None => false,
            }
        };
        if release && speech::release_segment(&core, &session).await.is_err() {
            self.note_lost().await;
        }
    }

    async fn note_lost(&self) {
        let st = self.session.state.lock().await;
        if let Some(d) = st.dictation.as_ref().filter(|d| d.id == self.id) {
            d.note_lost();
        }
    }

    /// Pushes the state and the level when they change. False when nobody listens any more.
    async fn report(&mut self, capture: Option<&Capture>) -> bool {
        let mut st = self.session.state.lock().await;
        let Some(d) = st.dictation.as_ref().filter(|d| d.id == self.id) else {
            return false;
        };
        let live_waits = usize::from(self.live.as_ref().is_some_and(|live| self.waiting.iter().any(|w| Arc::ptr_eq(w, live))));
        let at_engines = usize::from(self.active.as_ref().is_some_and(|(_, buffer)| buffer.is_finished()));
        let state = pb::SpeechDictation {
            hearing: self.vad.speaking(),
            pending: (self.waiting.len() - live_waits + at_engines) as u32,
            lost: d.lost.load(Ordering::Relaxed),
            stopping: d.stopping,
        };
        if !has_open_stream(&st) {
            st.dictation = None;
            return false;
        }
        if state != self.sent {
            send_event(&st, session_event::Event::Dictation(state));
            self.sent = state;
        }
        let level = capture.map_or(0.0, Capture::level);
        let step = ((level / LEVEL_STEP).round() * LEVEL_STEP).min(1.0);
        if (step - self.level).abs() >= LEVEL_STEP / 2.0 {
            send_event(&st, session_event::Event::SpeechLevel(pb::SpeechLevel { level: step }));
            self.level = step;
        }
        true
    }

    /// Everything is out after switching off: ends the dictation. False when a sentence is still at the engines.
    async fn finish(&self) -> bool {
        let mut st = self.session.state.lock().await;
        if st.speech.is_some() {
            return false;
        }
        if st.dictation.as_ref().is_some_and(|d| d.id == self.id) {
            st.dictation = None;
            emit_phase(&st, SpeechPhase::Ended);
        }
        true
    }
}
