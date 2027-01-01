//! Speech audio: the Gateway captures the microphone centrally and pushes a speech segment's audio to the backends that declare `audio-input` (decision 0045).
//!
//! A speech segment (`speech::Segment`) has at most one [`SegmentAudio`]:
//! - [`Capture`]: starts a capture child process (default `parec`, 16 kHz s16le mono), reads its stdout into an [`AudioBuffer`], and computes the input level at the same time.
//! - [`AudioBuffer`]: keeps audio in memory indexed by session byte offset (offset 0 is where capture started); when over the limit, the oldest is dropped. Offsets only increase.
//! - One push task per engine that declares `audio-input` (`feed`): opens the `SpeechAudio` bidirectional stream, sends `open`, sends `chunk`s in order,
//!   and sends `end` on release. If the backend sends `replay{from_offset}` on the reverse stream, the read pointer is moved back and data is resent from the buffer.
//! - On release, [`SegmentAudio::finish`] runs first: it stops capture, waits for the buffer to finish, and waits for each push task to send `end`; only then does the caller send `SpeechRelease`.
//! - When the segment ends (`SegmentAudio` is dropped), the push tasks are aborted and the capture process is killed; the buffer is dropped with them.
//!
//! Privacy: audio is kept in memory and never logged. Logs record only byte counts, error codes and status. The only way it reaches disk is audio retention (decision 0056, `retain.rs`),
//! which is off by default: when `speech_audio_retain_dir` is written, [`SegmentAudio::finish`] hands the finished utterance to the background encoder.

use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures_util::FutureExt;
use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::{
    speech_audio_in, speech_audio_out, AudioFormat, SpeechAudioChunk, SpeechAudioEnd, SpeechAudioIn,
    SpeechAudioOpen,
};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{mpsc, watch, Notify};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::Channel;

use crate::retain::{self, Marker, RetainConfig, Utterance};

/// Audio bytes per second: 16 kHz, 16-bit, mono.
pub(crate) const BYTES_PER_SECOND: usize = 16_000 * 2;

/// At most this many bytes per `chunk` (100 ms).
const CHUNK_BYTES: usize = BYTES_PER_SECOND / 10;

/// Upper limit for waiting on capture to finish on release. After the capture process is killed, what remains in the pipe is usually read within a few milliseconds.
const DRAIN_LIMIT: Duration = Duration::from_millis(500);

/// Upper limit for waiting for push tasks to send `end` on release. If exceeded, release proceeds anyway and the backend ends on `SpeechRelease`.
const END_SENT_LIMIT: Duration = Duration::from_secs(1);

/// Capture settings, from `[gateway] speech_audio_command` and `speech_audio_max_secs`.
#[derive(Debug, Clone)]
pub(crate) struct AudioConfig {
    pub command: Vec<String>,
    /// The chosen microphone (decision 0083), passed to the capture command as `PULSE_SOURCE`; `None` leaves the system default.
    pub device: Option<String>,
    pub max_bytes: usize,
    /// How many bytes at the start of a segment are replaced by silence (`speech_audio_lead_in_ms`): the start prompt sound plays during this time and must not be recorded.
    pub lead_in_bytes: usize,
    /// Decision 0056: `None` when audio retention is off.
    pub retain: Option<RetainConfig>,
}

impl AudioConfig {
    pub(crate) fn from_gateway(section: &crate::config::GatewaySection) -> Self {
        Self {
            command: section.speech_audio_command.clone(),
            device: section.audio_input_device_now(),
            max_bytes: section.speech_audio_max_secs as usize * BYTES_PER_SECOND,
            // Whole samples only.
            lead_in_bytes: (section.speech_audio_lead_in_ms as usize * BYTES_PER_SECOND / 1000) & !1,
            retain: RetainConfig::from_gateway(section),
        }
    }
}

// ---------------------------------------------------------------------------
// Buffer
// ---------------------------------------------------------------------------

/// Result of one buffer read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Read {
    /// One chunk of audio from `offset` (`offset` may be larger than requested: the buffer has already dropped the earlier part).
    Chunk { offset: u64, pcm: Vec<u8> },
    /// No new audio now; capture is still in progress.
    Pending,
    /// Everything has been read; the session audio totals `total` bytes.
    End { total: u64 },
}

#[derive(Debug, Default)]
struct State {
    /// The offset of `data[0]`.
    base: u64,
    data: Vec<u8>,
    /// The total byte count once capture has finished.
    ended: Option<u64>,
}

/// In-memory buffer keeping audio by session offset, with a limit.
#[derive(Debug)]
pub(crate) struct AudioBuffer {
    state: Mutex<State>,
    max_bytes: usize,
    /// Incremented each time there is new data or capture finishes; push tasks wake up on it.
    version: watch::Sender<u64>,
}

impl AudioBuffer {
    pub(crate) fn new(max_bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State::default()),
            // The limit must hold at least one chunk, and stays sample-aligned.
            max_bytes: (max_bytes.max(CHUNK_BYTES)) & !1,
            version: watch::channel(0).0,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bump(&self) {
        self.version.send_modify(|v| *v += 1);
    }

    /// Appends audio. The caller guarantees an even length (sample-aligned). When over the limit, the oldest part is dropped.
    pub(crate) fn push(&self, bytes: &[u8]) {
        debug_assert!(bytes.len() % 2 == 0);
        if bytes.is_empty() {
            return;
        }
        {
            let mut st = self.lock();
            if st.ended.is_some() {
                return;
            }
            st.data.extend_from_slice(bytes);
            if st.data.len() > self.max_bytes {
                let drop = (st.data.len() - self.max_bytes) & !1;
                st.data.drain(..drop);
                st.base += drop as u64;
            }
        }
        self.bump();
    }

    /// Capture finishes: no more audio will come. Calling it again has no side effect.
    pub(crate) fn finish(&self) {
        {
            let mut st = self.lock();
            if st.ended.is_none() {
                st.ended = Some(st.base + st.data.len() as u64);
            }
        }
        self.bump();
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.lock().ended.is_some()
    }

    /// The earliest offset in the buffer.
    pub(crate) fn base(&self) -> u64 {
        self.lock().base
    }

    /// Total bytes so far (including those already dropped by the limit).
    pub(crate) fn total(&self) -> u64 {
        let st = self.lock();
        st.base + st.data.len() as u64
    }

    /// Reads up to `max` bytes from `cursor` (rounded to even). If `cursor` is earlier than the earliest position in the buffer, reads from the earliest position.
    pub(crate) fn read(&self, cursor: u64, max: usize) -> Read {
        let st = self.lock();
        let total = st.base + st.data.len() as u64;
        let from = cursor.max(st.base);
        if from < total {
            let start = (from - st.base) as usize;
            let len = (st.data.len() - start).min(max & !1);
            return Read::Chunk {
                offset: from,
                pcm: st.data[start..start + len].to_vec(),
            };
        }
        match st.ended {
            Some(total) => Read::End { total },
            None => Read::Pending,
        }
    }

    fn subscribe(&self) -> watch::Receiver<u64> {
        self.version.subscribe()
    }

    /// A copy of everything still in the buffer, from the earliest offset (what audio retention stores). Call it after capture has finished.
    fn snapshot(&self) -> Vec<u8> {
        self.lock().data.clone()
    }
}

// ---------------------------------------------------------------------------
// Capture
// ---------------------------------------------------------------------------

/// Level of an s16le segment: peak divided by full scale, then square-rooted for perceptual scaling, clamped to 0..1 (consistent with the level reader of `backends/asr`).
pub(crate) fn level_of(chunk: &[u8]) -> f32 {
    let peak = chunk
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs())
        .max()
        .unwrap_or(0);
    (peak as f32 / 32768.0).sqrt().clamp(0.0, 1.0)
}

/// Capture process: reads its stdout into the buffer. Dropping it aborts the read task (the child process is killed with it).
#[derive(Debug)]
pub(crate) struct Capture {
    pub(crate) buffer: Arc<AudioBuffer>,
    level: Arc<AtomicU32>,
    stop: Arc<Notify>,
    task: JoinHandle<()>,
}

impl Capture {
    /// Starts the capture process. If it cannot start (command missing, etc.), returns an error explanation, with no audio. Must be called inside the tokio runtime.
    pub(crate) fn start(config: &AudioConfig) -> Result<Self, String> {
        let (program, args) = config
            .command
            .split_first()
            .ok_or_else(|| "no capture command configured".to_string())?;
        let mut command = Command::new(program);
        if let Some(device) = &config.device {
            // libpulse clients such as `parec` record from this source; if it is not there (unplugged), the sound server gives the system default instead.
            command.env("PULSE_SOURCE", device);
        }
        let mut child = command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("capture command failed to start: {}", e.kind()))?;
        let mut stdout = child.stdout.take().ok_or_else(|| "capture command has no standard output".to_string())?;
        let buffer = AudioBuffer::new(config.max_bytes);
        let lead_in_bytes = config.lead_in_bytes;
        let level = Arc::new(AtomicU32::new(0f32.to_bits()));
        let stop = Arc::new(Notify::new());
        let task = {
            let (buffer, level, stop) = (buffer.clone(), level.clone(), stop.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; CHUNK_BYTES];
                // The number of bytes read may be odd: the extra byte is kept for the next read, so that what is pushed into the buffer is always whole samples.
                let mut spare: Option<u8> = None;
                // The start prompt sound plays right after the press, while capture is already running (it must start before the press): the first `lead_in_bytes` are replaced by silence,
                // so the sound is neither recognised nor retained. Offsets and timing do not change.
                let mut silence_left = lead_in_bytes;
                let mut push_samples = |bytes: &[u8], spare: &mut Option<u8>| {
                    let mut data = Vec::with_capacity(bytes.len() + 1);
                    data.extend(spare.take());
                    data.extend_from_slice(bytes);
                    if data.len() % 2 == 1 {
                        *spare = data.pop();
                    }
                    if silence_left > 0 {
                        let n = silence_left.min(data.len());
                        data[..n].fill(0);
                        silence_left -= n;
                    }
                    if !data.is_empty() {
                        level.store(level_of(&data).to_bits(), Ordering::Relaxed);
                        buffer.push(&data);
                    }
                };
                let mut stopped = false;
                loop {
                    tokio::select! {
                        biased;
                        _ = stop.notified() => { stopped = true; break; }
                        read = stdout.read(&mut buf) => match read {
                            Ok(0) | Err(_) => break,
                            Ok(n) => push_samples(&buf[..n], &mut spare),
                        },
                    }
                }
                if stopped {
                    // Release: kill the capture and read the rest left in the pipe.
                    let _ = child.start_kill();
                    let _ = tokio::time::timeout(DRAIN_LIMIT, async {
                        loop {
                            match stdout.read(&mut buf).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => push_samples(&buf[..n], &mut spare),
                            }
                        }
                    })
                    .await;
                } else {
                    // The capture process exited by itself. Do not finish: the engine keeps waiting, and it is finished on release.
                    eprintln!("pinshuo-gateway: speech capture process exited early");
                    stop.notified().await;
                }
                level.store(0f32.to_bits(), Ordering::Relaxed);
                let _ = child.wait().await;
                buffer.finish();
            })
        };
        Ok(Self {
            buffer,
            level,
            stop,
            task,
        })
    }
}

impl Capture {
    /// A buffer somebody else fills (a sentence cut out of a dictation, decision 0078), with the same stop-and-finish behaviour on release.
    fn fed(buffer: Arc<AudioBuffer>) -> Self {
        let stop = Arc::new(Notify::new());
        let task = {
            let (buffer, stop) = (buffer.clone(), stop.clone());
            tokio::spawn(async move {
                stop.notified().await;
                buffer.finish();
            })
        };
        Self { buffer, level: Arc::new(AtomicU32::new(0f32.to_bits())), stop, task }
    }

    /// Current input level, 0 to 1.
    pub(crate) fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    /// Stops capturing and waits until the buffer is complete.
    pub(crate) async fn stop(&self) -> bool {
        self.stop.notify_one();
        let mut updates = self.buffer.subscribe();
        tokio::time::timeout(DRAIN_LIMIT * 2, async {
            while !self.buffer.is_finished() {
                if updates.changed().await.is_err() {
                    break;
                }
            }
        })
        .await
        .is_ok()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// ---------------------------------------------------------------------------
// Push
// ---------------------------------------------------------------------------

/// One engine's push task. Aborts the task when dropped.
#[derive(Debug)]
struct Feeder {
    /// Engine id; used only to say, in logs, which lane this is.
    engine: String,
    task: JoinHandle<()>,
    /// Becomes true once the task has sent `end`.
    end_sent: watch::Receiver<bool>,
}

impl Drop for Feeder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Handles one reverse message from the backend: returns the read pointer to move back to (`replay`), or `None`.
fn handle_out(out: pinshuo_proto::engine::SpeechAudioOut) -> Option<u64> {
    match out.msg {
        Some(speech_audio_out::Msg::Replay(replay)) => Some(replay.from_offset),
        None => None,
    }
}

/// Push task: opens a `SpeechAudio` stream, sends the buffered audio to the backend in order, and handles `replay`. Ends quietly when the backend closes the stream or errors.
async fn feed(
    buffer: Arc<AudioBuffer>,
    mut client: EngineServiceClient<Channel>,
    session_id: String,
    end_sent: watch::Sender<bool>,
) {
    let (tx, rx) = mpsc::channel::<SpeechAudioIn>(32);
    let mut cursor = buffer.base();
    let open = SpeechAudioIn {
        msg: Some(speech_audio_in::Msg::Open(SpeechAudioOpen {
            session_id,
            format: AudioFormat::PcmS16le16kMono as i32,
            start_offset: cursor,
        })),
    };
    if tx.send(open).await.is_err() {
        return;
    }
    let mut inbound = match client.speech_audio(ReceiverStream::new(rx)).await {
        Ok(response) => response.into_inner(),
        Err(status) => {
            eprintln!("pinshuo-gateway: backend could not open audio stream code={:?}", status.code());
            return;
        }
    };
    let mut updates = buffer.subscribe();
    let mut sent_end = false;
    loop {
        // First drain any replay that has already arrived, then send data.
        while let Some(message) = inbound.message().now_or_never() {
            match message {
                Ok(Some(out)) => {
                    if let Some(from) = handle_out(out) {
                        cursor = from;
                    }
                }
                _ => return, // The backend closed the stream or errored: stop pushing
            }
        }
        updates.borrow_and_update();
        match buffer.read(cursor, CHUNK_BYTES) {
            Read::Chunk { offset, pcm } => {
                cursor = offset + pcm.len() as u64;
                let chunk = SpeechAudioIn {
                    msg: Some(speech_audio_in::Msg::Chunk(SpeechAudioChunk { offset, pcm })),
                };
                if tx.send(chunk).await.is_err() {
                    return;
                }
                continue;
            }
            Read::End { total } => {
                if !sent_end {
                    let end = SpeechAudioIn {
                        msg: Some(speech_audio_in::Msg::End(SpeechAudioEnd { total })),
                    };
                    if tx.send(end).await.is_err() {
                        return;
                    }
                    sent_end = true;
                    let _ = end_sent.send(true);
                }
            }
            Read::Pending => {}
        }
        // Wait for new audio, or a reverse message from the backend.
        tokio::select! {
            changed = updates.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            message = inbound.message() => match message {
                Ok(Some(out)) => {
                    if let Some(from) = handle_out(out) {
                        cursor = from;
                    }
                }
                _ => return,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Audio of one speech segment
// ---------------------------------------------------------------------------

/// One speech segment's capture plus each engine's push tasks, attached to `Segment::audio`. Dropped when the segment ends, which terminates the capture and pushes.
#[derive(Debug)]
pub(crate) struct SegmentAudio {
    capture: Capture,
    feeders: Vec<Feeder>,
    /// Decision 0085: the audio comes from the frontend's upload.
    from_client: bool,
    /// Decision 0056: present when audio retention is on. The utterance is handed over once, on release.
    retain: Option<(RetainConfig, Utterance)>,
    retained: std::sync::atomic::AtomicBool,
    /// Decision 0082: stands in the store from [`SegmentAudio::mark_recording`] until the audio is written, or the segment is dropped.
    marker: Mutex<Option<Marker>>,
}

impl SegmentAudio {
    /// Starts capture. If it cannot start, returns an error explanation. Must be called before the press reaches the backend, so that offset 0 is not later than the press.
    pub(crate) fn start(config: &AudioConfig) -> Result<Self, String> {
        Ok(Self::with(config, Capture::start(config)?))
    }

    /// The audio of an utterance that the caller writes into `buffer` itself and finishes there.
    pub(crate) fn fed(config: &AudioConfig, buffer: Arc<AudioBuffer>) -> Self {
        Self::with(config, Capture::fed(buffer))
    }

    fn with(config: &AudioConfig, capture: Capture) -> Self {
        Self {
            capture,
            feeders: Vec::new(),
            from_client: false,
            retain: config.retain.clone().map(|retain| (retain, Utterance::new(std::time::SystemTime::now()))),
            retained: std::sync::atomic::AtomicBool::new(false),
            marker: Mutex::new(None),
        }
    }

    /// Says in the retention store that this utterance is being recorded (decision 0082). Nothing when retention is off.
    pub(crate) fn mark_recording(&self) {
        if let Some((config, utterance)) = &self.retain {
            *self.marker.lock().unwrap_or_else(|e| e.into_inner()) = Marker::create(config, utterance);
        }
    }

    /// The id under which this utterance's audio is retained (decision 0056); `None` when retention is off. The decision events carry it.
    pub(crate) fn retained_id(&self) -> Option<&str> {
        self.retain.as_ref().map(|(_, utterance)| utterance.id.as_str())
    }

    /// The audio captured so far: 16 kHz s16le mono.
    pub(crate) fn pcm(&self) -> Vec<u8> {
        self.capture.buffer.snapshot()
    }

    /// Starts a push task for one engine. Called after its `SpeechPress` succeeds.
    pub(crate) fn attach(&mut self, engine: &str, client: EngineServiceClient<Channel>, session_id: String) {
        let (sent_tx, sent_rx) = watch::channel(false);
        let task = tokio::spawn(feed(self.capture.buffer.clone(), client, session_id, sent_tx));
        self.feeders.push(Feeder {
            engine: engine.to_string(),
            task,
            end_sent: sent_rx,
        });
    }

    /// Current input level, 0 to 1.
    pub(crate) fn level(&self) -> f32 {
        self.capture.level()
    }

    /// Audio the frontend records and uploads (decision 0085): nothing is captured here.
    pub(crate) fn client(config: &AudioConfig) -> Self {
        let mut audio = Self::fed(config, AudioBuffer::new(config.max_bytes));
        audio.from_client = true;
        audio
    }

    /// Appends uploaded audio (whole samples). Returns `false` when this segment does not take uploads or has finished.
    pub(crate) fn push_client(&self, pcm: &[u8]) -> bool {
        if !self.from_client || self.capture.buffer.is_finished() {
            return false;
        }
        self.capture.level.store(level_of(pcm).to_bits(), Ordering::Relaxed);
        self.capture.buffer.push(pcm);
        true
    }

    /// Release, first half: stops capture and waits for the buffer to finish. Returns whether it finished in time. The lifecycle then leaves `Captured` (a tap edge, decision 0064) and the caller goes on
    /// with [`SegmentAudio::await_ends`]. Calling it again has no side effect.
    pub(crate) async fn drain(&self) -> bool {
        let drained = self.capture.stop().await;
        if !drained {
            eprintln!(
                "pinshuo-gateway: capture did not finish within {} ms on release; {} bytes buffered; releasing anyway",
                (DRAIN_LIMIT * 2).as_millis(),
                self.capture.buffer.total()
            );
        }
        drained
    }

    /// Hands the captured utterance to the background encoder, once (decision 0056). It returns at once and never delays the release. Only meaningful after a successful [`SegmentAudio::drain`];
    /// it is the audio-retention tap's whole job, called from the `Captured` edge.
    pub(crate) fn retain_once(&self) {
        if let Some((config, utterance)) = &self.retain {
            if !self.retained.swap(true, Ordering::Relaxed) {
                let marker = self.marker.lock().unwrap_or_else(|e| e.into_inner()).take();
                let encoding = retain::submit(config.clone(), utterance.clone(), self.capture.buffer.snapshot());
                // The marker goes after the audio is there, so a reader never sees neither. When nothing is encoded (too short, busy), it goes now.
                if let (Some(marker), Some(encoding)) = (marker, encoding) {
                    tokio::spawn(async move {
                        let _ = encoding.await;
                        drop(marker);
                    });
                }
            }
        }
    }

    /// Release, second half: waits for each push task to send `end`. The caller sends `SpeechRelease` only after this returns. It has a limit and will not wait indefinitely: push tasks that have already
    /// ended (the backend closed the stream) are not waited for. On timeout or early end it still returns normally (the caller still sends release), but logs which lane it was and how many bytes were buffered;
    /// the log records only engine ids and byte counts, never audio content or recognized text.
    pub(crate) async fn await_ends(&self) {
        let waits = self.feeders.iter().map(|feeder| {
            let mut sent = feeder.end_sent.clone();
            let task = &feeder.task;
            async move {
                while !*sent.borrow_and_update() && !task.is_finished() {
                    tokio::select! {
                        changed = sent.changed() => if changed.is_err() { break },
                        _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                    }
                }
            }
        });
        let _ = tokio::time::timeout(END_SENT_LIMIT, futures_util::future::join_all(waits)).await;
        // Check each lane: a push that did not send `end` either timed out (the task is still running), or the task ended early (the backend closed the stream or errored).
        let total = self.capture.buffer.total();
        for feeder in &self.feeders {
            if *feeder.end_sent.borrow() {
                continue;
            }
            if feeder.task.is_finished() {
                eprintln!(
                    "pinshuo-gateway: audio push for engine {} ended before sending end (backend closed the stream or errored); {} bytes buffered; releasing anyway",
                    feeder.engine, total
                );
            } else {
                eprintln!(
                    "pinshuo-gateway: engine {} did not send end within {} ms; {} bytes buffered; releasing anyway",
                    feeder.engine,
                    END_SENT_LIMIT.as_millis(),
                    total
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl SegmentAudio {
        /// The whole release in one call, as the flow does it with the retention tap on the edge between the halves.
        async fn finish(&self) {
            if self.drain().await {
                self.retain_once();
            }
            self.await_ends().await;
        }
    }

    fn pcm(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn the_buffer_reads_in_order_and_ends() {
        let b = AudioBuffer::new(1 << 20);
        assert_eq!(b.read(0, 100), Read::Pending);
        b.push(&pcm(10));
        b.push(&pcm(6));
        let Read::Chunk { offset, pcm: first } = b.read(0, 8) else { panic!() };
        assert_eq!((offset, first.len()), (0, 8));
        let Read::Chunk { offset, pcm: rest } = b.read(8, 100) else { panic!() };
        assert_eq!((offset, rest.len()), (8, 8));
        assert_eq!(b.read(16, 100), Read::Pending);
        b.finish();
        assert_eq!(b.read(16, 100), Read::End { total: 16 });
        // Accepts no new data after finishing.
        b.push(&pcm(4));
        assert_eq!(b.total(), 16);
    }

    #[test]
    fn a_read_never_splits_a_sample() {
        let b = AudioBuffer::new(1 << 20);
        b.push(&pcm(10));
        let Read::Chunk { pcm, .. } = b.read(0, 7) else { panic!() };
        assert_eq!(pcm.len(), 6);
    }

    #[test]
    fn replay_from_an_earlier_offset_rereads_the_buffer() {
        let b = AudioBuffer::new(1 << 20);
        b.push(&pcm(20));
        b.finish();
        let Read::Chunk { offset, .. } = b.read(4, 100) else { panic!() };
        assert_eq!(offset, 4);
        let Read::Chunk { offset, pcm } = b.read(0, 100) else { panic!() };
        assert_eq!((offset, pcm.len()), (0, 20));
    }

    #[test]
    fn the_cap_drops_the_oldest_and_reads_start_from_what_is_left() {
        // The limit is at least one chunk (3200 bytes): fill past it with data larger than that.
        let b = AudioBuffer::new(CHUNK_BYTES);
        b.push(&pcm(CHUNK_BYTES));
        b.push(&pcm(1000));
        assert_eq!(b.total(), CHUNK_BYTES as u64 + 1000);
        assert_eq!(b.base(), 1000);
        // Asked to resend from 0: serve from the earliest position in the buffer, so offset is larger than requested.
        let Read::Chunk { offset, pcm } = b.read(0, 1 << 20) else { panic!() };
        assert_eq!(offset, 1000);
        assert_eq!(pcm.len(), CHUNK_BYTES);
    }

    #[test]
    fn level_is_a_perceptual_peak() {
        let silent = vec![0u8; 64];
        assert_eq!(level_of(&silent), 0.0);
        let loud: Vec<u8> = i16::MAX.to_le_bytes().to_vec();
        assert!(level_of(&loud) > 0.99);
        assert_eq!(level_of(&[1]), 0.0);
    }

    #[tokio::test]
    async fn the_chosen_microphone_reaches_the_capture_command() {
        let config = AudioConfig {
            command: vec!["sh".into(), "-c".into(), r#"printf %s "$PULSE_SOURCE"; exec sleep 30"#.into()],
            device: Some("mic-one!".into()),
            max_bytes: 1 << 20,
            lead_in_bytes: 0,
            retain: None,
        };
        let capture = Capture::start(&config).unwrap();
        for _ in 0..200 {
            if capture.buffer.total() >= 8 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(capture.buffer.read(0, 64), Read::Chunk { offset: 0, pcm: b"mic-one!".to_vec() });
    }

    #[tokio::test]
    async fn the_capture_command_feeds_the_buffer_and_stops_on_request() {
        // After writing 6400 bytes, exec into sleep, keeping the pipe open until stopped.
        let config = AudioConfig {
            command: vec!["sh".into(), "-c".into(), "head -c 6400 /dev/zero; exec sleep 30".into()],
            max_bytes: 1 << 20,
            device: None,
            lead_in_bytes: 0,
            retain: None,
        };
        let audio = SegmentAudio::start(&config).expect("sh is present in the test environment");
        for _ in 0..100 {
            if audio.capture.buffer.total() >= 6400 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(audio.capture.buffer.total(), 6400);
        assert!(!audio.capture.buffer.is_finished());
        audio.finish().await;
        assert!(audio.capture.buffer.is_finished());
        assert_eq!(audio.capture.buffer.read(6400, 10), Read::End { total: 6400 });
    }

    #[tokio::test]
    async fn a_released_segment_is_retained_under_the_id_its_events_carry() {
        let dir = tempfile::tempdir().unwrap();
        // One second of audio, then keep the pipe open until stopped. The stand-in encoder copies its input.
        let retain = RetainConfig::from_gateway(&{
            let mut section: crate::config::GatewaySection = toml::from_str("listen = \"unix:/tmp/x.sock\"").unwrap();
            section.speech_audio_retain_dir = Some(dir.path().to_string_lossy().into_owned());
            section.speech_audio_retain_command = vec!["sh".into(), "-c".into(), "cat > \"$0\"".into(), "{output}".into()];
            section
        });
        let config = AudioConfig {
            command: vec!["sh".into(), "-c".into(), "head -c 32000 /dev/zero; exec sleep 30".into()],
            max_bytes: 1 << 20,
            device: None,
            lead_in_bytes: 0,
            retain,
        };
        let audio = SegmentAudio::start(&config).unwrap();
        let id = audio.retained_id().expect("retention is on").to_string();
        for _ in 0..100 {
            if audio.capture.buffer.total() >= 32000 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        audio.finish().await;
        // A second release must not store it twice.
        audio.finish().await;
        let day = format!("{}-{}-{}", &id[..4], &id[4..6], &id[6..8]);
        let file = dir.path().join(day).join(format!("{id}.opus"));
        for _ in 0..200 {
            if file.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(std::fs::read(&file).unwrap().len(), 32000);
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn without_a_retention_directory_a_segment_has_no_id() {
        let config = AudioConfig {
            command: vec!["sh".into(), "-c".into(), "exec sleep 30".into()],
            max_bytes: 1 << 20,
            device: None,
            lead_in_bytes: 0,
            retain: None,
        };
        let audio = SegmentAudio::start(&config).unwrap();
        assert_eq!(audio.retained_id(), None);
    }

    #[tokio::test]
    async fn a_missing_capture_command_is_an_error_not_a_silent_engine() {
        let config = AudioConfig {
            command: vec!["/nonexistent/pinshuo-capture".into()],
            max_bytes: 1 << 20,
            device: None,
            lead_in_bytes: 0,
            retain: None,
        };
        assert!(SegmentAudio::start(&config).is_err());
    }

    #[tokio::test]
    async fn the_start_of_a_segment_is_silenced_without_moving_offsets() {
        // 0.1 s of loud samples (0x7f7f) with a 0.05 s (1600-byte) lead-in: the first 1600 bytes become zero, the rest is untouched, the total is unchanged.
        let config = AudioConfig {
            command: vec!["sh".into(), "-c".into(), "head -c 3200 /dev/zero | tr '\\000' '\\177'; exec sleep 30".into()],
            device: None,
            max_bytes: 1 << 20,
            lead_in_bytes: 1600,
            retain: None,
        };
        let audio = SegmentAudio::start(&config).unwrap();
        for _ in 0..100 {
            if audio.capture.buffer.total() >= 3200 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(audio.capture.buffer.total(), 3200);
        let Read::Chunk { offset, pcm } = audio.capture.buffer.read(0, 3200) else { panic!("audio expected") };
        assert_eq!((offset, pcm.len()), (0, 3200));
        assert!(pcm[..1600].iter().all(|b| *b == 0), "lead-in is silent");
        assert!(pcm[1600..].iter().all(|b| *b == 0x7f), "the rest is untouched");
    }
}
