//! Virtual microphone writer (pinshuo decision 0045): the Gateway captures the microphone once and pushes the audio of one speech session to the backend over `SpeechAudio`.
//!
//! The voice assistants for Sogou and Doubao only read the system microphone and cannot take a stream. So a private PulseAudio runs in the container: a null-sink serves as the "virtual microphone",
//! and the voice assistant's `PULSE_SOURCE` points to its monitor (see each `launch.py`). This module assembles the audio pushed by the Gateway by offset,
//! and writes it into this null-sink at real-time speed with `pacat`. The benefit: if the voice assistant cannot reach the cloud, or the hotkey restarts recording, the backend can ask the Gateway
//! to resend the audio since the key was pressed ([`AudioInput::replay`]) and feed it into the virtual microphone again, so the speech before the retry is not lost.
//!
//! Key points:
//! - **Offsets are authoritative.** Chunks carry byte offsets within the session; after a resend there are duplicates and early arrivals, and [`Assembler`] de-duplicates and reorders by offset, emitting only contiguous bytes.
//!   If the offset does not line up (the Gateway's cache has already dropped earlier audio), wait a short time ([`AudioConfig::gap_wait`]) and then skip the gap.
//! - **Real-time speed.** The null-sink already consumes at real-time speed; here we write at real-time speed ourselves ([`AudioConfig::bytes_per_sec`]), so no seconds of audio pile up in the pipeline,
//!   and "the audio has finished playing" can be computed ([`AudioInput::drained`]). Releasing the hotkey waits for it to finish playing, otherwise the voice assistant would miss the tail. The cost is that a resend delays everything by the length of the resend.
//!   Whether the cloud accepts audio faster than real time has not been verified, so we do not run ahead.
//! - **Keepalive.** The private PulseAudio null-sink goes to IDLE when it has no input; when a stream connects again and it returns to RUNNING, it first renders a large block of silence ahead
//!   (measured 0.5 to 2 seconds, depending on when it wakes). During that time it does not consume the audio we write, so the writer falls behind real time, and releasing the hotkey waits for that backlog to play out.
//!   So a low-latency stream that plays silence into the null-sink ([`KeepaliveCommand`]) stays resident between sessions, keeping it RUNNING, and `pacat` connects without this pause when a key is pressed.
//! - **Audio stays in memory.** Not written to disk, not logged (logs only contain byte counts and event names). `pacat`'s standard output is discarded.

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pinshuo_proto::engine::speech_audio_out::Msg as OutMsg;
use pinshuo_proto::engine::{SpeechAudioOut, SpeechAudioReplay};
use crate::serve::ReplayTx;


/// Audio format used by the protocol: 16 kHz, 16-bit, mono, 32000 bytes per second.
pub const BYTES_PER_SEC: u64 = 32_000;

#[derive(Debug, Clone)]
pub struct AudioConfig {
    /// Speed at which audio is written to the virtual microphone (bytes per second). Raised in tests.
    pub bytes_per_sec: u64,
    /// Maximum amount of audio that may be written ahead into the pipeline (wait beyond that). Too large makes the "finished" judgment late; too small risks underruns.
    pub lead: Duration,
    /// After a key press or restart of recording, how long to wait before writing the first chunk: the voice assistant has a start-up delay before recording, and audio written too early is wasted by the null-sink.
    pub start_delay: Duration,
    /// Maximum time to wait when the offset has a gap before skipping past it.
    pub gap_wait: Duration,
    /// Maximum number of bytes to hold for chunks that cannot be placed yet; beyond that, skip the gap directly.
    pub max_pending: usize,
    /// Upper limit for waiting for audio to finish playing after release; when reached, stop waiting and release the hotkey.
    pub drain_max: Duration,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            bytes_per_sec: BYTES_PER_SEC,
            lead: Duration::from_millis(100),
            start_delay: Duration::from_millis(150),
            gap_wait: Duration::from_millis(500),
            max_pending: 4 << 20,
            drain_max: Duration::from_secs(20),
        }
    }
}

// ---------------------------------------------------------------------------
// Reassembly by offset
// ---------------------------------------------------------------------------

/// A contiguous run of audio that can be written out.
pub type Piece = (u64, Vec<u8>);

/// Assembles arriving chunks into contiguous bytes by offset: de-duplicates, reorders, and skips gaps that do not fill in time. Pure logic; time is passed in by the caller.
pub struct Assembler {
    /// The next offset to emit.
    expected: u64,
    /// Chunks after `expected` waiting for the earlier ones to fill in (keyed by offset).
    pending: BTreeMap<u64, Vec<u8>>,
    pending_bytes: usize,
    /// Start time of a gap: there are held chunks, but the earliest one does not connect to `expected`.
    gap_since: Option<Instant>,
    gap_wait: Duration,
    max_pending: usize,
}

impl Assembler {
    pub fn new(start: u64, gap_wait: Duration, max_pending: usize) -> Self {
        Self {
            expected: start,
            pending: BTreeMap::new(),
            pending_bytes: 0,
            gap_since: None,
            gap_wait,
            max_pending,
        }
    }

    pub fn expected(&self) -> u64 {
        self.expected
    }

    /// Restart from `from`: drop held chunks.
    pub fn reset(&mut self, from: u64) {
        self.expected = from;
        self.pending.clear();
        self.pending_bytes = 0;
        self.gap_since = None;
    }

    /// Accepts a chunk, and returns the part that can now be emitted in order.
    pub fn push(&mut self, offset: u64, pcm: &[u8], now: Instant) -> Vec<Piece> {
        let end = offset + pcm.len() as u64;
        if !pcm.is_empty() && end > self.expected {
            let (offset, data) = if offset < self.expected {
                (self.expected, &pcm[(self.expected - offset) as usize..])
            } else {
                (offset, pcm)
            };
            match self.pending.get_mut(&offset) {
                Some(old) if old.len() >= data.len() => {}
                Some(old) => {
                    self.pending_bytes += data.len() - old.len();
                    *old = data.to_vec();
                }
                None => {
                    self.pending_bytes += data.len();
                    self.pending.insert(offset, data.to_vec());
                }
            }
        }
        let mut out = self.drain(now);
        if self.pending_bytes > self.max_pending {
            out.extend(self.skip_gap(now));
        }
        out
    }

    /// Time advances: skip past the gap if it has been waited on long enough.
    pub fn tick(&mut self, now: Instant) -> Vec<Piece> {
        match self.gap_since {
            Some(since) if now.saturating_duration_since(since) >= self.gap_wait => self.skip_gap(now),
            _ => Vec::new(),
        }
    }

    /// Whether any held chunk is waiting on a gap.
    pub fn has_gap(&self) -> bool {
        self.gap_since.is_some()
    }

    fn skip_gap(&mut self, now: Instant) -> Vec<Piece> {
        if let Some((&first, _)) = self.pending.iter().next() {
            if first > self.expected {
                self.expected = first;
            }
        }
        self.drain(now)
    }

    fn drain(&mut self, now: Instant) -> Vec<Piece> {
        let mut out = Vec::new();
        while let Some((&at, _)) = self.pending.iter().next() {
            if at > self.expected {
                break;
            }
            let data = self.pending.remove(&at).unwrap_or_default();
            self.pending_bytes -= data.len();
            let end = at + data.len() as u64;
            if end <= self.expected {
                continue; // already fully emitted
            }
            let skip = (self.expected - at) as usize;
            out.push((self.expected, data[skip..].to_vec()));
            self.expected = end;
        }
        // Progress resets the gap timer; with no held chunks there is no gap.
        self.gap_since = if self.pending.is_empty() {
            None
        } else if !out.is_empty() || self.gap_since.is_none() {
            Some(now)
        } else {
            self.gap_since
        };
        out
    }
}

// ---------------------------------------------------------------------------
// Writing to the virtual microphone
// ---------------------------------------------------------------------------

/// Writer end for the virtual microphone. Dropping it ends it (unplayed audio is discarded with it).
pub trait AudioSink: Send {
    fn write(&mut self, pcm: &[u8]) -> io::Result<()>;
}

/// A new writer end is created each time one is needed (rebuilt when recording restarts).
pub type SinkFactory = Box<dyn Fn() -> io::Result<Box<dyn AudioSink>> + Send + Sync>;

/// Writer end backed by a child process (`pacat` by default): standard input takes raw s16le mono 16 kHz.
pub struct CommandSink {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl CommandSink {
    pub fn spawn(argv: &[String], env: &[(String, String)]) -> io::Result<Self> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "audio writer command is empty"))?;
        let mut child = Command::new(program)
            .args(args)
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take();
        Ok(Self { child, stdin })
    }
}

impl AudioSink for CommandSink {
    fn write(&mut self, pcm: &[u8]) -> io::Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "writer end is closed"))?;
        stdin.write_all(pcm)?;
        stdin.flush()
    }
}

impl Drop for CommandSink {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Default writer-end factory: starts the `argv` child process with `env` (for example `PULSE_SERVER`).
pub fn command_factory(argv: Vec<String>, env: Vec<(String, String)>) -> SinkFactory {
    Box::new(move || Ok(Box::new(CommandSink::spawn(&argv, &env)?) as Box<dyn AudioSink>))
}

// ---------------------------------------------------------------------------
// Keepalive stream
// ---------------------------------------------------------------------------

/// Keepalive stream command: a `pacat` that continuously plays silence into the virtual microphone (standard input from `/dev/zero`), so the null-sink stays RUNNING between sessions too.
/// Same arguments as the write command, except the stream name differs and it is low-latency (`--latency-msec`).
#[derive(Debug, Clone)]
pub struct KeepaliveCommand {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Supervisor for the keepalive process: starts it if absent, restarts it after a while if it died. Killed on drop.
struct Keepalive {
    cmd: KeepaliveCommand,
    child: Option<Child>,
    /// Do not try to start again before this time (back-off after the process exits or fails to start).
    next_try: Instant,
    /// Number of exits or failed starts, only used to limit logging.
    failures: u32,
}

/// How long to wait before restarting after the keepalive process exits or fails to start.
const KEEPALIVE_RETRY: Duration = Duration::from_secs(2);

impl Keepalive {
    fn new(cmd: KeepaliveCommand) -> Self {
        Self {
            cmd,
            child: None,
            next_try: Instant::now(),
            failures: 0,
        }
    }

    fn spawn(&self) -> io::Result<Child> {
        let (program, args) = self
            .cmd
            .argv
            .split_first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "keepalive command is empty"))?;
        Command::new(program)
            .args(args)
            .envs(self.cmd.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::from(std::fs::File::open("/dev/zero")?))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    }

    /// Ensures it is running. Cheap (a single `try_wait`); the writer thread calls it every time it wakes.
    fn ensure(&mut self) {
        if let Some(child) = &mut self.child {
            match child.try_wait() {
                Ok(None) => return,
                _ => {
                    self.child = None;
                    self.failures += 1;
                    if self.failures <= 3 {
                        eprintln!("pinshuo-audio-input: AUDIO event=keepalive_exited count={}", self.failures);
                    }
                    self.next_try = Instant::now() + KEEPALIVE_RETRY;
                }
            }
        }
        if Instant::now() < self.next_try {
            return;
        }
        match self.spawn() {
            Ok(child) => {
                if self.failures == 0 {
                    eprintln!("pinshuo-audio-input: AUDIO event=keepalive_started");
                }
                self.child = Some(child);
                // It may exit right after starting because PulseAudio is not ready yet; the next wake-up detects that and restarts it after back-off.
                self.next_try = Instant::now() + KEEPALIVE_RETRY;
            }
            Err(e) => {
                self.failures += 1;
                if self.failures <= 3 {
                    eprintln!("pinshuo-audio-input: AUDIO event=keepalive_start_failed error={}", e.kind());
                }
                self.next_try = Instant::now() + KEEPALIVE_RETRY;
            }
        }
    }
}

impl Drop for Keepalive {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// ---------------------------------------------------------------------------
// Shared state and writer thread
// ---------------------------------------------------------------------------

struct Stream {
    id: u64,
    replay: ReplayTx,
}

struct State {
    /// The current speech session (from key press to end).
    session: Option<String>,
    /// Incremented on each session start, resend, and end; the writer thread only writes progress back when the epoch matches, so old progress does not overwrite new progress.
    epoch: u64,
    stream: Option<Stream>,
    next_stream: u64,
    /// The Gateway has opened the stream at least once: this session's audio goes through here.
    seen_stream: bool,
    ended_total: Option<u64>,
    /// Position just after the last offset written to the virtual microphone.
    written_to: u64,
    /// Expected time at which the written audio will finish playing.
    play_end: Instant,
    /// Cannot write to the virtual microphone (fails to start or the pipe breaks): stop waiting for it to finish playing.
    broken: bool,
}

struct Inner {
    cfg: AudioConfig,
    state: Mutex<State>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum Cmd {
    Begin { epoch: u64 },
    Open { start: u64 },
    Chunk { offset: u64, pcm: Vec<u8> },
    /// Restart: drop what has not been written, reassemble from `from`, rebuild the writer end, and wait for `Resume` before writing again.
    Rewind { epoch: u64, from: u64 },
    Resume,
    Stop { epoch: u64 },
}

/// Entry point for audio pushed by the Gateway: one per backend process, shared by the speech engine and the gRPC service.
pub struct AudioInput {
    inner: Arc<Inner>,
    tx: Mutex<mpsc::Sender<Cmd>>,
}

impl AudioInput {
    /// Starts the writer thread. `factory` creates the writer end when a write is needed. No keepalive stream.
    pub fn new(cfg: AudioConfig, factory: SinkFactory) -> Self {
        Self::with_keepalive(cfg, factory, None)
    }

    /// Same as [`new`](Self::new), but also keeps a keepalive stream resident between sessions so the virtual microphone's null-sink stays RUNNING (see the module notes).
    /// If the keepalive process dies it is restarted automatically; whether it can start or not does not affect writing audio.
    pub fn with_keepalive(cfg: AudioConfig, factory: SinkFactory, keepalive: Option<KeepaliveCommand>) -> Self {
        let inner = Arc::new(Inner {
            cfg,
            state: Mutex::new(State {
                session: None,
                epoch: 0,
                stream: None,
                next_stream: 0,
                seen_stream: false,
                ended_total: None,
                written_to: 0,
                play_end: Instant::now(),
                broken: false,
            }),
        });
        let (tx, rx) = mpsc::channel();
        let writer = Writer::new(inner.clone(), rx, factory, keepalive.map(Keepalive::new));
        std::thread::Builder::new()
            .name("pinshuo-audio-writer".to_string())
            .spawn(move || writer.run())
            .expect("failed to start the audio writer thread");
        Self {
            inner,
            tx: Mutex::new(tx),
        }
    }

    pub fn config(&self) -> &AudioConfig {
        &self.inner.cfg
    }

    fn send(&self, cmd: Cmd) {
        let _ = lock(&self.tx).send(cmd);
    }

    /// Speech session key press succeeded: prepare to receive this session's audio, clearing everything left by the previous session.
    pub fn begin(&self, session: &str) {
        let epoch = {
            let mut st = lock(&self.inner.state);
            st.epoch += 1;
            st.session = Some(session.to_string());
            st.stream = None;
            st.seen_stream = false;
            st.ended_total = None;
            st.written_to = 0;
            st.play_end = Instant::now();
            st.broken = false;
            st.epoch
        };
        self.send(Cmd::Begin { epoch });
    }

    /// Session ends (confirmed, cancelled, no speech, or failed): discard audio that has not finished playing, and end the writer end.
    pub fn finish(&self, session: &str) {
        let epoch = {
            let mut st = lock(&self.inner.state);
            if st.session.as_deref() != Some(session) {
                return;
            }
            st.epoch += 1;
            st.session = None;
            st.stream = None;
            st.seen_stream = false;
            st.ended_total = None;
            st.epoch
        };
        self.send(Cmd::Stop { epoch });
    }

    /// The Gateway opened the audio stream for this session. Returns the stream number (later chunk, end and close messages carry it, so late messages from the old stream do not affect the new one).
    /// Returns an error when the session is not the current one. When the same session is reopened, existing progress is kept and de-duplicated by offset.
    pub fn open(&self, session: &str, start_offset: u64, replay: ReplayTx) -> Result<u64, &'static str> {
        let (id, first) = {
            let mut st = lock(&self.inner.state);
            if st.session.as_deref() != Some(session) {
                return Err("speech session does not exist or has already ended");
            }
            st.next_stream += 1;
            let id = st.next_stream;
            st.stream = Some(Stream { id, replay });
            let first = !st.seen_stream;
            st.seen_stream = true;
            (id, first)
        };
        if first {
            self.send(Cmd::Open { start: start_offset });
        }
        Ok(id)
    }

    /// One chunk of audio. Dropped when the session has changed or the stream has been replaced by a new one.
    pub fn chunk(&self, session: &str, stream: u64, offset: u64, pcm: Vec<u8>) {
        {
            let st = lock(&self.inner.state);
            if st.session.as_deref() != Some(session) || st.stream.as_ref().map(|s| s.id) != Some(stream) {
                return;
            }
        }
        self.send(Cmd::Chunk { offset, pcm });
    }

    /// The Gateway released the key: no new audio after this, `total` bytes in all.
    pub fn end(&self, session: &str, stream: u64, total: u64) {
        let mut st = lock(&self.inner.state);
        if st.session.as_deref() == Some(session) && st.stream.as_ref().map(|s| s.id) == Some(stream) {
            st.ended_total = Some(total);
        }
    }

    /// The stream has ended (closed by either side): no more audio is added; what has been received plays out as usual. The session is not cancelled.
    pub fn close_stream(&self, session: &str, stream: u64) {
        let mut st = lock(&self.inner.state);
        if st.session.as_deref() == Some(session) && st.stream.as_ref().map(|s| s.id) == Some(stream) {
            st.stream = None;
        }
    }

    /// Whether this session's audio goes through here (the Gateway has opened a stream).
    pub fn active(&self, session: &str) -> bool {
        let st = lock(&self.inner.state);
        st.session.as_deref() == Some(session) && st.seen_stream
    }

    /// Asks the Gateway to resend the audio since the key was pressed, and has the writer end start over (pauses writing until [`resume`](Self::resume)).
    /// Returns true if the resend request was sent to the Gateway; false if there is no open stream (the writer end is still reset in this case, and will receive everything from the start once a stream opens).
    pub fn replay(&self, session: &str) -> bool {
        let (epoch, sent) = {
            let mut st = lock(&self.inner.state);
            if st.session.as_deref() != Some(session) {
                return false;
            }
            st.epoch += 1;
            st.written_to = 0;
            st.play_end = Instant::now();
            st.broken = false;
            let sent = st
                .stream
                .as_ref()
                .map(|s| {
                    s.replay
                        .try_send(Ok(SpeechAudioOut {
                            msg: Some(OutMsg::Replay(SpeechAudioReplay { from_offset: 0 })),
                        }))
                        .is_ok()
                })
                .unwrap_or(false);
            (st.epoch, sent)
        };
        self.send(Cmd::Rewind { epoch, from: 0 });
        sent
    }

    /// After the voice assistant restarts recording: start writing (after a short wait, so it has begun reading the microphone).
    pub fn resume(&self, session: &str) {
        if lock(&self.inner.state).session.as_deref() == Some(session) {
            self.send(Cmd::Resume);
        }
    }

    /// Whether all audio of this session has finished playing: the Gateway sent `end`, all bytes have been written out, and the written audio has finished playing.
    /// Returns true when there is no audio stream or the writer end is broken (nothing to wait for).
    pub fn drained(&self, session: &str) -> bool {
        let st = lock(&self.inner.state);
        if st.session.as_deref() != Some(session) || !st.seen_stream || st.broken {
            return true;
        }
        match st.ended_total {
            Some(total) => st.written_to >= total && Instant::now() >= st.play_end,
            None => false,
        }
    }
}

struct Writer {
    inner: Arc<Inner>,
    rx: mpsc::Receiver<Cmd>,
    factory: SinkFactory,
    sink: Option<Box<dyn AudioSink>>,
    asm: Assembler,
    ready: VecDeque<Piece>,
    epoch: u64,
    active: bool,
    /// Audio has been received: later `Open` calls no longer reset the starting point.
    touched: bool,
    held: bool,
    hold_until: Instant,
    /// Time at which the already-written audio finishes playing.
    head: Instant,
    written_to: u64,
    broken: bool,
    keepalive: Option<Keepalive>,
}

/// How many consecutive write failures before the writer end is considered broken.
const SINK_FAILURES: u32 = 3;

impl Writer {
    fn new(inner: Arc<Inner>, rx: mpsc::Receiver<Cmd>, factory: SinkFactory, keepalive: Option<Keepalive>) -> Self {
        let now = Instant::now();
        let asm = Assembler::new(0, inner.cfg.gap_wait, inner.cfg.max_pending);
        Self {
            inner,
            rx,
            factory,
            sink: None,
            asm,
            ready: VecDeque::new(),
            epoch: 0,
            active: false,
            touched: false,
            held: false,
            hold_until: now,
            head: now,
            written_to: 0,
            broken: false,
            keepalive,
        }
    }

    fn run(mut self) {
        loop {
            if let Some(keepalive) = &mut self.keepalive {
                keepalive.ensure();
            }
            match self.rx.recv_timeout(self.wait()) {
                Ok(cmd) => self.handle(cmd),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            // Process all queued commands at once, then advance writing.
            while let Ok(cmd) = self.rx.try_recv() {
                self.handle(cmd);
            }
            self.pump();
        }
    }

    fn wait(&self) -> Duration {
        const IDLE: Duration = Duration::from_millis(500);
        const BUSY: Duration = Duration::from_millis(40);
        if !self.active {
            return IDLE;
        }
        let now = Instant::now();
        let mut wait = BUSY;
        if !self.ready.is_empty() && !self.held {
            let until_hold = self.hold_until.saturating_duration_since(now);
            let until_room = self.head.saturating_duration_since(now).saturating_sub(self.inner.cfg.lead);
            wait = wait.min(until_hold.max(until_room).max(Duration::from_millis(1)));
        }
        wait
    }

    fn handle(&mut self, cmd: Cmd) {
        let now = Instant::now();
        match cmd {
            Cmd::Begin { epoch } => {
                self.reset(0, epoch, now);
                self.active = true;
                self.touched = false;
            }
            Cmd::Open { start } => {
                if !self.touched {
                    self.asm.reset(start);
                    self.hold_until = now + self.inner.cfg.start_delay;
                    self.touched = true;
                }
            }
            Cmd::Chunk { offset, pcm } => {
                if self.active {
                    self.touched = true;
                    let pieces = self.asm.push(offset, &pcm, now);
                    self.ready.extend(pieces);
                }
            }
            Cmd::Rewind { epoch, from } => {
                self.reset(from, epoch, now);
                self.active = true;
                self.touched = true;
                self.held = true;
            }
            Cmd::Resume => {
                self.held = false;
                self.hold_until = now + self.inner.cfg.start_delay;
            }
            Cmd::Stop { epoch } => {
                self.reset(0, epoch, now);
                self.active = false;
            }
        }
    }

    fn reset(&mut self, from: u64, epoch: u64, now: Instant) {
        self.epoch = epoch;
        self.asm.reset(from);
        self.ready.clear();
        self.sink = None; // drop the writer end; unplayed audio is discarded with it
        self.held = false;
        self.hold_until = now;
        self.head = now;
        self.written_to = from;
        self.broken = false;
        self.publish();
    }

    fn pump(&mut self) {
        if !self.active {
            return;
        }
        let now = Instant::now();
        let more = self.asm.tick(now);
        self.ready.extend(more);
        if !self.held && now >= self.hold_until {
            while self.head <= now + self.inner.cfg.lead {
                let Some((offset, data)) = self.ready.pop_front() else {
                    break;
                };
                // If the write fails this chunk is dropped (`write` has already marked it broken, and no longer waits for it to finish playing).
                if !self.broken {
                    self.write(&data);
                }
                let play = Duration::from_secs_f64(data.len() as f64 / self.inner.cfg.bytes_per_sec as f64);
                self.head = self.head.max(now) + play;
                self.written_to = offset + data.len() as u64;
            }
        }
        self.publish();
    }

    /// Writes a chunk to the writer end; creates the writer end if there is none. Returns false on failure (after several consecutive failures it is marked broken).
    fn write(&mut self, data: &[u8]) -> bool {
        for attempt in 0..SINK_FAILURES {
            if self.sink.is_none() {
                match (self.factory)() {
                    Ok(sink) => self.sink = Some(sink),
                    Err(e) => {
                        eprintln!("pinshuo-audio-input: AUDIO event=sink_start_failed attempt={} error={}", attempt + 1, e.kind());
                        continue;
                    }
                }
            }
            match self.sink.as_mut().map(|s| s.write(data)) {
                Some(Ok(())) => return true,
                Some(Err(e)) => {
                    eprintln!("pinshuo-audio-input: AUDIO event=sink_write_failed attempt={} error={}", attempt + 1, e.kind());
                    self.sink = None;
                }
                None => {}
            }
        }
        self.broken = true;
        eprintln!("pinshuo-audio-input: AUDIO event=sink_broken");
        false
    }

    fn publish(&self) {
        let mut st = lock(&self.inner.state);
        if st.epoch == self.epoch {
            st.written_to = self.written_to;
            st.play_end = self.head;
            st.broken = self.broken;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc as tokio_mpsc;
    use tonic::Status;

    fn t0() -> Instant {
        Instant::now()
    }

    fn asm() -> Assembler {
        Assembler::new(0, Duration::from_millis(500), 1 << 20)
    }

    fn bytes(pieces: &[Piece]) -> Vec<u8> {
        pieces.iter().flat_map(|(_, d)| d.clone()).collect()
    }

    fn sleeper() -> KeepaliveCommand {
        KeepaliveCommand { argv: vec!["sleep".into(), "30".into()], env: Vec::new() }
    }

    fn alive(pid: u32) -> bool {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }

    #[test]
    fn keepalive_starts_once_and_is_left_alone_while_it_runs() {
        let mut k = Keepalive::new(sleeper());
        k.ensure();
        let pid = k.child.as_ref().expect("started").id();
        k.ensure();
        k.ensure();
        assert_eq!(k.child.as_ref().map(|c| c.id()), Some(pid), "a live process is not restarted");
        assert_eq!(k.failures, 0);
    }

    #[test]
    fn keepalive_that_dies_is_restarted_after_a_backoff() {
        let mut k = Keepalive::new(sleeper());
        k.ensure();
        let old = k.child.as_ref().unwrap().id();
        {
            let child = k.child.as_mut().unwrap();
            child.kill().unwrap();
            child.wait().unwrap();
        }
        k.ensure();
        assert!(k.child.is_none(), "it was just found dead: back off first, do not restart immediately");
        assert_eq!(k.failures, 1);
        k.next_try = Instant::now();
        k.ensure();
        let new = k.child.as_ref().expect("restarted after back-off").id();
        assert_ne!(new, old);
    }

    #[test]
    fn keepalive_is_killed_with_its_owner() {
        let mut k = Keepalive::new(sleeper());
        k.ensure();
        let pid = k.child.as_ref().unwrap().id();
        assert!(alive(pid));
        drop(k);
        assert!(!alive(pid), "killed and reaped on drop");
    }

    #[test]
    fn keepalive_with_a_missing_program_backs_off_and_does_not_panic() {
        let mut k = Keepalive::new(KeepaliveCommand { argv: vec!["/nonexistent/pinshuo-pacat".into()], env: Vec::new() });
        k.ensure();
        assert!(k.child.is_none());
        assert_eq!(k.failures, 1);
        k.ensure();
        assert_eq!(k.failures, 1, "no retry during back-off");
        let empty = Keepalive::new(KeepaliveCommand { argv: Vec::new(), env: Vec::new() });
        let mut empty = empty;
        empty.ensure();
        assert!(empty.child.is_none());
    }

    #[test]
    fn audio_input_with_keepalive_still_writes_audio() {
        let sunk = Arc::new(Mutex::new(Vec::<u8>::new()));
        let sink = sunk.clone();
        struct Collect(Arc<Mutex<Vec<u8>>>);
        impl AudioSink for Collect {
            fn write(&mut self, pcm: &[u8]) -> io::Result<()> {
                self.0.lock().unwrap().extend_from_slice(pcm);
                Ok(())
            }
        }
        let cfg = AudioConfig { bytes_per_sec: 32_000_000, start_delay: Duration::from_millis(1), ..AudioConfig::default() };
        let audio = AudioInput::with_keepalive(
            cfg,
            Box::new(move || Ok(Box::new(Collect(sink.clone())) as Box<dyn AudioSink>)),
            Some(sleeper()),
        );
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        audio.begin("s");
        let stream = audio.open("s", 0, tx).unwrap();
        audio.chunk("s", stream, 0, vec![1, 2, 3, 4]);
        audio.end("s", stream, 4);
        for _ in 0..200 {
            if audio.drained("s") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(audio.drained("s"));
        assert_eq!(*sunk.lock().unwrap(), vec![1, 2, 3, 4]);
        audio.finish("s");
    }

    #[test]
    fn in_order_chunks_pass_straight_through() {
        let mut a = asm();
        let now = t0();
        assert_eq!(a.push(0, &[1, 2], now), vec![(0, vec![1, 2])]);
        assert_eq!(a.push(2, &[3, 4], now), vec![(2, vec![3, 4])]);
        assert_eq!(a.expected(), 4);
    }

    #[test]
    fn a_chunk_ahead_waits_for_the_one_before_it() {
        let mut a = asm();
        let now = t0();
        assert!(a.push(4, &[5, 6], now).is_empty());
        assert!(a.has_gap());
        let out = a.push(0, &[1, 2, 3, 4], now);
        assert_eq!(bytes(&out), vec![1, 2, 3, 4, 5, 6]);
        assert!(!a.has_gap());
    }

    #[test]
    fn duplicates_and_overlaps_are_written_once() {
        let mut a = asm();
        let now = t0();
        assert_eq!(bytes(&a.push(0, &[1, 2, 3, 4], now)), vec![1, 2, 3, 4]);
        assert!(a.push(0, &[1, 2, 3, 4], now).is_empty(), "entire chunk is a duplicate");
        assert_eq!(bytes(&a.push(2, &[3, 4, 5, 6], now)), vec![5, 6], "only the second half that has not been given out");
        assert_eq!(a.expected(), 6);
    }

    #[test]
    fn a_gap_is_skipped_only_after_it_has_waited_long_enough() {
        let mut a = asm();
        let start = t0();
        assert!(a.push(6, &[7, 8], start).is_empty());
        assert!(a.tick(start + Duration::from_millis(400)).is_empty(), "not waited long enough yet");
        let out = a.tick(start + Duration::from_millis(500));
        assert_eq!(out, vec![(6, vec![7, 8])]);
        assert_eq!(a.expected(), 8);
    }

    #[test]
    fn progress_restarts_the_gap_timer() {
        let mut a = asm();
        let start = t0();
        assert!(a.push(10, &[9, 9], start).is_empty());
        // At 400 ms the front block is filled in, but there is still a gap: the timer restarts.
        let out = a.push(0, &[1, 1], start + Duration::from_millis(400));
        assert_eq!(bytes(&out), vec![1, 1]);
        assert!(a.tick(start + Duration::from_millis(700)).is_empty());
        assert!(!a.tick(start + Duration::from_millis(900)).is_empty());
    }

    #[test]
    fn too_much_pending_skips_the_gap_at_once() {
        let mut a = Assembler::new(0, Duration::from_secs(60), 4);
        let now = t0();
        assert!(a.push(10, &[1, 1], now).is_empty());
        let out = a.push(12, &[2, 2, 2], now);
        assert_eq!(bytes(&out), vec![1, 1, 2, 2, 2]);
    }

    #[test]
    fn reset_drops_what_was_waiting() {
        let mut a = asm();
        let now = t0();
        assert!(a.push(8, &[1, 1], now).is_empty());
        a.reset(0);
        assert!(!a.has_gap());
        assert_eq!(bytes(&a.push(0, &[2, 2], now)), vec![2, 2]);
        assert!(a.tick(now + Duration::from_secs(5)).is_empty());
    }

    // ---- Writer thread: fake writer end, speed raised ----

    #[derive(Default)]
    struct Played {
        /// All bytes received by each writer end instance (one instance per rebuild).
        sinks: Mutex<Vec<Vec<u8>>>,
    }

    struct FakeSink(Arc<Played>, usize);
    impl AudioSink for FakeSink {
        fn write(&mut self, pcm: &[u8]) -> io::Result<()> {
            lock(&self.0.sinks)[self.1].extend_from_slice(pcm);
            Ok(())
        }
    }

    fn fast() -> AudioConfig {
        AudioConfig {
            bytes_per_sec: 32_000_000, // 1000x speed
            lead: Duration::from_millis(5),
            start_delay: Duration::from_millis(5),
            gap_wait: Duration::from_millis(60),
            max_pending: 1 << 20,
            drain_max: Duration::from_secs(5),
        }
    }

    fn input(cfg: AudioConfig) -> (AudioInput, Arc<Played>) {
        let played = Arc::new(Played::default());
        let p = played.clone();
        let factory: SinkFactory = Box::new(move || {
            let mut sinks = lock(&p.sinks);
            sinks.push(Vec::new());
            Ok(Box::new(FakeSink(p.clone(), sinks.len() - 1)) as Box<dyn AudioSink>)
        });
        (AudioInput::new(cfg, factory), played)
    }

    fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !ok() {
            assert!(Instant::now() < deadline, "timed out waiting: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn pcm(tag: u8, len: usize) -> Vec<u8> {
        vec![tag; len]
    }

    fn open(a: &AudioInput, session: &str) -> (u64, tokio_mpsc::Receiver<Result<SpeechAudioOut, Status>>) {
        let (tx, rx) = tokio_mpsc::channel(8);
        let id = a.open(session, 0, tx).expect("open stream");
        (id, rx)
    }

    #[test]
    fn pushed_audio_reaches_the_sink_in_offset_order_and_drains_after_end() {
        let (a, played) = input(fast());
        a.begin("s");
        let (id, _rx) = open(&a, "s");
        assert!(a.active("s"));
        assert!(!a.drained("s"), "no end yet, so not finished playing");
        // Out-of-order arrival: the second chunk arrives first.
        a.chunk("s", id, 3200, pcm(2, 3200));
        a.chunk("s", id, 0, pcm(1, 3200));
        a.chunk("s", id, 6400, pcm(3, 1600));
        a.end("s", id, 8000);
        wait_for("finished playing", || a.drained("s"));
        let sinks = lock(&played.sinks);
        assert_eq!(sinks.len(), 1);
        let mut want = pcm(1, 3200);
        want.extend(pcm(2, 3200));
        want.extend(pcm(3, 1600));
        assert_eq!(sinks[0], want);
    }

    #[test]
    fn drain_follows_real_time_pacing() {
        // Real speed: a 3200-byte (100 ms) chunk takes a while to play; it must not be counted as finished as soon as end is received.
        let cfg = AudioConfig {
            bytes_per_sec: BYTES_PER_SEC,
            lead: Duration::from_millis(20),
            start_delay: Duration::from_millis(0),
            ..fast()
        };
        let (a, _played) = input(cfg);
        a.begin("s");
        let (id, _rx) = open(&a, "s");
        let started = Instant::now();
        for i in 0..4u64 {
            a.chunk("s", id, i * 3200, pcm(1, 3200));
        }
        a.end("s", id, 4 * 3200);
        wait_for("finished playing", || a.drained("s"));
        assert!(started.elapsed() >= Duration::from_millis(380), "400 ms of audio must not finish faster: {:?}", started.elapsed());
    }

    #[test]
    fn replay_asks_the_gateway_and_restarts_the_sink_from_the_top() {
        let (a, played) = input(fast());
        a.begin("s");
        let (id, mut rx) = open(&a, "s");
        a.chunk("s", id, 0, pcm(1, 3200));
        wait_for("first chunk written", || lock(&played.sinks).first().is_some_and(|s| s.len() == 3200));

        assert!(a.replay("s"), "there is a stream, so the resend request was sent");
        let asked = rx.try_recv().expect("the reverse stream has replay").expect("not an error");
        assert_eq!(asked.msg, Some(OutMsg::Replay(SpeechAudioReplay { from_offset: 0 })));
        assert!(!a.drained("s"), "after a resend, it must play again");

        // Pause writing until resume. The late real-time chunk (offset 3200) arrives before the resent block 0.
        a.chunk("s", id, 3200, pcm(2, 3200));
        a.chunk("s", id, 0, pcm(1, 3200));
        a.chunk("s", id, 3200, pcm(2, 3200));
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(lock(&played.sinks).len(), 1, "do not write a new writer end before resume");
        a.resume("s");
        a.end("s", id, 6400);
        wait_for("resend finished playing", || a.drained("s"));
        let sinks = lock(&played.sinks);
        assert_eq!(sinks.len(), 2, "writer end was rebuilt once during resend");
        let mut want = pcm(1, 3200);
        want.extend(pcm(2, 3200));
        assert_eq!(sinks[1], want, "the new writer end receives the whole run from the start, each chunk only once");
    }

    #[test]
    fn replay_without_an_open_stream_reports_it_was_not_sent() {
        let (a, _played) = input(fast());
        a.begin("s");
        assert!(!a.replay("s"));
        assert!(!a.replay("other"));
    }

    #[test]
    fn a_stream_for_another_session_is_refused_and_a_stale_stream_is_ignored() {
        let (a, played) = input(fast());
        a.begin("s");
        let (tx, _rx) = tokio_mpsc::channel(1);
        assert!(a.open("other", 0, tx).is_err());
        let (old, _rx1) = open(&a, "s");
        let (new, _rx2) = open(&a, "s");
        a.chunk("s", old, 0, pcm(9, 3200)); // late chunk from the old stream
        a.chunk("s", new, 0, pcm(1, 3200));
        a.end("s", old, 1); // end from the old stream does not count either
        a.end("s", new, 3200);
        wait_for("finished playing", || a.drained("s"));
        assert_eq!(lock(&played.sinks)[0], pcm(1, 3200));
    }

    #[test]
    fn finish_drops_unplayed_audio_and_later_chunks_are_ignored() {
        let cfg = AudioConfig {
            start_delay: Duration::from_secs(10), // never writes
            ..fast()
        };
        let (a, played) = input(cfg);
        a.begin("s");
        let (id, _rx) = open(&a, "s");
        a.chunk("s", id, 0, pcm(1, 3200));
        a.finish("s");
        assert!(!a.active("s"));
        a.chunk("s", id, 3200, pcm(1, 3200));
        std::thread::sleep(Duration::from_millis(50));
        assert!(lock(&played.sinks).is_empty());
        assert!(a.drained("s"), "session is gone, nothing to wait for");
    }

    #[test]
    fn a_broken_sink_does_not_make_the_release_wait() {
        let factory: SinkFactory = Box::new(|| Err(io::Error::new(io::ErrorKind::NotFound, "no pacat")));
        let a = AudioInput::new(fast(), factory);
        a.begin("s");
        let (id, _rx) = open(&a, "s");
        a.chunk("s", id, 0, pcm(1, 3200));
        a.end("s", id, 3200);
        wait_for("writer end judged broken, and no longer waiting", || a.drained("s"));
    }

    #[test]
    fn a_session_without_a_stream_has_nothing_to_wait_for() {
        let (a, _played) = input(fast());
        a.begin("s");
        assert!(!a.active("s"));
        assert!(a.drained("s"));
    }

    #[test]
    fn a_gap_left_by_an_evicted_gateway_cache_is_skipped() {
        let (a, played) = input(fast());
        a.begin("s");
        let (id, _rx) = open(&a, "s");
        a.chunk("s", id, 0, pcm(1, 3200));
        assert!(a.replay("s"));
        // The Gateway's cache only has what's after 6400: resend from 6400.
        a.chunk("s", id, 6400, pcm(2, 3200));
        a.resume("s");
        a.end("s", id, 9600);
        wait_for("gap skipped after waiting and finished playing", || a.drained("s"));
        let sinks = lock(&played.sinks);
        assert_eq!(sinks.last().unwrap(), &pcm(2, 3200));
    }
}
