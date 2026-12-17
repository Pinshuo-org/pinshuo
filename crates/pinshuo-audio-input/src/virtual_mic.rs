//! 虚拟麦克风写入(pinshuo 决策 0045):Gateway 统一采集麦克风,经 `SpeechAudio` 把一次语音会话的音频推给后端。
//!
//! 搜狗、豆包的语音助手只会读系统麦克风,收不了流。所以容器里起一个私有的 PulseAudio:一个 null-sink 当"虚拟麦克风",
//! 语音助手的 `PULSE_SOURCE` 指向它的 monitor(见各自的 `launch.py`);本模块把 Gateway 推来的音频按偏移整理好,
//! 用 `pacat` 以实时速度写进这个 null-sink。这样做的好处是:语音助手连不上云端、热键重新录音之后,后端可以要求 Gateway
//! 把按下以来的音频重发一遍([`AudioInput::replay`]),再灌进虚拟麦克风,重试前说的那一段不会丢。
//!
//! 几个要点:
//! - **偏移为准。** chunk 带会话里的字节偏移;重发之后会有重复和提前到达的块,[`Assembler`] 按偏移去重、重排,只往外给连续的字节。
//!   偏移对不上(Gateway 的缓存已经丢掉了更早的音频)时,等一小会儿([`AudioConfig::gap_wait`])就跳过空洞。
//! - **实时速度。** null-sink 本来就按实时消耗;这里自己按实时速度写([`AudioConfig::bytes_per_sec`]),所以管道里不会积几秒的音频,
//!   "音频已经放完"是能算出来的([`AudioInput::drained`])。松开热键要等它放完,否则语音助手会少收一截。代价是重发之后整体延后一个重发长度。
//!   云端能不能接受比实时更快的音频没有验证过,所以不抢跑。
//! - **保活。** 私有 PulseAudio 的 null-sink 没有任何输入时会进入 IDLE;下一次有流连上、它回到 RUNNING 的时候,会先往前渲染一大块静音
//!   (实测 0.5 到 2 秒,取决于唤醒的时机),这段时间里它不消耗我们写入的音频,写入端于是一直落后实时,松开热键要等这段落后放完。
//!   所以会话之间常驻一个往 null-sink 播静音的低延迟流([`KeepaliveCommand`]),让它一直是 RUNNING,按下时 `pacat` 连上就没有这段停顿。
//! - **音频只在内存里。** 不落盘,不写日志(日志只有字节数和事件名),`pacat` 的标准输出丢弃。

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pinshuo_proto::engine::speech_audio_out::Msg as OutMsg;
use pinshuo_proto::engine::{SpeechAudioOut, SpeechAudioReplay};
use crate::serve::ReplayTx;


/// 协议里的音频格式:16 kHz、16 位、单声道,每秒 32000 字节。
pub const BYTES_PER_SEC: u64 = 32_000;

#[derive(Debug, Clone)]
pub struct AudioConfig {
    /// 写进虚拟麦克风的速度(字节每秒)。测试里调大。
    pub bytes_per_sec: u64,
    /// 管道里最多提前放多久的音频(再多就等)。太大则"放完"的判断晚,太小则容易欠载。
    pub lead: Duration,
    /// 按下或重新开始录音之后,等多久再写第一块:语音助手开始录音有个启动时间,太早写的音频会被 null-sink 白白消耗掉。
    pub start_delay: Duration,
    /// 偏移出现空洞时最多等多久,再跳过去。
    pub gap_wait: Duration,
    /// 等不到的块最多暂存多少字节;超过就直接跳过空洞。
    pub max_pending: usize,
    /// 松开之后等音频放完的上限;到了就不等,直接松开热键。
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
// 按偏移整理
// ---------------------------------------------------------------------------

/// 一段连续的、可以往外写的音频。
pub type Piece = (u64, Vec<u8>);

/// 按偏移把到达的块整理成连续的字节:去重、重排,空洞等不到时跳过。纯逻辑,时间由调用方传入。
pub struct Assembler {
    /// 下一个要往外给的偏移。
    expected: u64,
    /// 比 `expected` 靠后、等着前面补齐的块(键是偏移)。
    pending: BTreeMap<u64, Vec<u8>>,
    pending_bytes: usize,
    /// 空洞开始的时间:有暂存的块、但最靠前的那块不接在 `expected` 上。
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

    /// 从 `from` 重新开始:丢掉暂存的块。
    pub fn reset(&mut self, from: u64) {
        self.expected = from;
        self.pending.clear();
        self.pending_bytes = 0;
        self.gap_since = None;
    }

    /// 收一块,返回现在能按序往外写的部分。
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

    /// 时间推进:空洞等得够久就跳过去。
    pub fn tick(&mut self, now: Instant) -> Vec<Piece> {
        match self.gap_since {
            Some(since) if now.saturating_duration_since(since) >= self.gap_wait => self.skip_gap(now),
            _ => Vec::new(),
        }
    }

    /// 暂存的块里有没有在等空洞的。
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
                continue; // 整块都已经给过了
            }
            let skip = (self.expected - at) as usize;
            out.push((self.expected, data[skip..].to_vec()));
            self.expected = end;
        }
        // 有进展就重新计空洞的时间;没有暂存的块就没有空洞。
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
// 写进虚拟麦克风
// ---------------------------------------------------------------------------

/// 虚拟麦克风的写入端。丢弃时结束它(未放完的音频随之丢掉)。
pub trait AudioSink: Send {
    fn write(&mut self, pcm: &[u8]) -> io::Result<()>;
}

/// 每次需要写时创建一个新的写入端(重新开始录音时会重建)。
pub type SinkFactory = Box<dyn Fn() -> io::Result<Box<dyn AudioSink>> + Send + Sync>;

/// 用子进程(缺省是 `pacat`)当写入端:标准输入收原始 s16le 单声道 16 kHz。
pub struct CommandSink {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl CommandSink {
    pub fn spawn(argv: &[String], env: &[(String, String)]) -> io::Result<Self> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "音频写入命令为空"))?;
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
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "写入端已关闭"))?;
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

/// 缺省的写入端工厂:起 `argv` 子进程,带上 `env`(例如 `PULSE_SERVER`)。
pub fn command_factory(argv: Vec<String>, env: Vec<(String, String)>) -> SinkFactory {
    Box::new(move || Ok(Box::new(CommandSink::spawn(&argv, &env)?) as Box<dyn AudioSink>))
}

// ---------------------------------------------------------------------------
// 保活流
// ---------------------------------------------------------------------------

/// 保活流的命令:往虚拟麦克风持续播静音的 `pacat`(标准输入接 `/dev/zero`),让 null-sink 会话之间也保持 RUNNING。
/// 参数和写入命令一样,只是流名字不同,而且是低延迟的(`--latency-msec`)。
#[derive(Debug, Clone)]
pub struct KeepaliveCommand {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// 保活进程的看护:没有就起,死了过一会儿再起。丢弃时杀掉。
struct Keepalive {
    cmd: KeepaliveCommand,
    child: Option<Child>,
    /// 在这之前不再尝试起(进程刚退出或起不来时退避)。
    next_try: Instant,
    /// 退出或起不来的次数,只用来限制日志。
    failures: u32,
}

/// 保活进程退出或起不来之后,隔多久再起。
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
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "保活命令为空"))?;
        Command::new(program)
            .args(args)
            .envs(self.cmd.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::from(std::fs::File::open("/dev/zero")?))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    }

    /// 保证它在跑。便宜(只有一次 `try_wait`),写入线程每次醒来都调用。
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
                // 刚起来可能马上因为 PulseAudio 还没就绪而退出;下一次醒来发现了再按退避重起。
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
// 共享状态和写入线程
// ---------------------------------------------------------------------------

struct Stream {
    id: u64,
    replay: ReplayTx,
}

struct State {
    /// 当前语音会话(引擎按下之后、结束之前)。
    session: Option<String>,
    /// 每次会话开始、重发、结束加一;写入线程只在 epoch 一致时回写进度,免得旧的进度盖掉新的。
    epoch: u64,
    stream: Option<Stream>,
    next_stream: u64,
    /// Gateway 至少打开过一次流:这个会话的音频走这里。
    seen_stream: bool,
    ended_total: Option<u64>,
    /// 已经写进虚拟麦克风的最后一个偏移之后的位置。
    written_to: u64,
    /// 写出去的音频预计放完的时间。
    play_end: Instant,
    /// 写不进虚拟麦克风(起不来或管道断了):不再等它放完。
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
    /// 重新开始:丢掉没写的,从 `from` 起重新整理,写入端重建,等 `Resume` 再写。
    Rewind { epoch: u64, from: u64 },
    Resume,
    Stop { epoch: u64 },
}

/// Gateway 推来的音频的入口:每个后端进程一个,语音引擎和 gRPC 服务共用。
pub struct AudioInput {
    inner: Arc<Inner>,
    tx: Mutex<mpsc::Sender<Cmd>>,
}

impl AudioInput {
    /// 起写入线程。`factory` 在需要写的时候创建写入端。没有保活流。
    pub fn new(cfg: AudioConfig, factory: SinkFactory) -> Self {
        Self::with_keepalive(cfg, factory, None)
    }

    /// 同 [`new`](Self::new),另外在会话之间常驻一个保活流,让虚拟麦克风的 null-sink 一直是 RUNNING(见模块说明)。
    /// 保活进程挂了会自动重起;起不起得来都不影响写音频。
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
            .expect("起不来音频写入线程");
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

    /// 语音会话按下成功:准备接收这个会话的音频,上一个会话遗留的全部清掉。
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

    /// 会话结束(确认、取消、无语音、失败):丢掉没放完的音频,结束写入端。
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

    /// Gateway 打开了这个会话的音频流。返回流的编号(之后的 chunk、end、关闭都带它,旧流的迟到消息不影响新流)。
    /// 会话不是当前会话时出错。同一个会话重新打开时保留已有的进度,按偏移去重。
    pub fn open(&self, session: &str, start_offset: u64, replay: ReplayTx) -> Result<u64, &'static str> {
        let (id, first) = {
            let mut st = lock(&self.inner.state);
            if st.session.as_deref() != Some(session) {
                return Err("语音会话不存在,或已经结束");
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

    /// 一块音频。会话已经换了、流已经被新流取代时丢弃。
    pub fn chunk(&self, session: &str, stream: u64, offset: u64, pcm: Vec<u8>) {
        {
            let st = lock(&self.inner.state);
            if st.session.as_deref() != Some(session) || st.stream.as_ref().map(|s| s.id) != Some(stream) {
                return;
            }
        }
        self.send(Cmd::Chunk { offset, pcm });
    }

    /// Gateway 松开了:之后没有新音频,总共 `total` 字节。
    pub fn end(&self, session: &str, stream: u64, total: u64) {
        let mut st = lock(&self.inner.state);
        if st.session.as_deref() == Some(session) && st.stream.as_ref().map(|s| s.id) == Some(stream) {
            st.ended_total = Some(total);
        }
    }

    /// 流结束了(任何一方关闭):音频不再增加,已经收到的照常放完。会话不取消。
    pub fn close_stream(&self, session: &str, stream: u64) {
        let mut st = lock(&self.inner.state);
        if st.session.as_deref() == Some(session) && st.stream.as_ref().map(|s| s.id) == Some(stream) {
            st.stream = None;
        }
    }

    /// 这个会话的音频是否走这里(Gateway 打开过流)。
    pub fn active(&self, session: &str) -> bool {
        let st = lock(&self.inner.state);
        st.session.as_deref() == Some(session) && st.seen_stream
    }

    /// 要求 Gateway 把按下以来的音频重发一遍,并让写入端从头来过(暂停写,直到 [`resume`](Self::resume))。
    /// 返回真表示重发请求已经发给 Gateway;没有打开的流时返回假(这时写入端仍然重置,等流打开后会从头收到)。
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

    /// 语音助手重新开始录音之后:开始写(稍等一会儿,让它先开始读麦克风)。
    pub fn resume(&self, session: &str) {
        if lock(&self.inner.state).session.as_deref() == Some(session) {
            self.send(Cmd::Resume);
        }
    }

    /// 这个会话的音频是不是都放完了:Gateway 发了 `end`、总字节数都写出去了、写出去的也放完了。
    /// 没有音频流、写入端坏了时返回真(没什么可等的)。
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
    /// 收到过音频:之后的 `Open` 不再重设起点。
    touched: bool,
    held: bool,
    hold_until: Instant,
    /// 已经写出去的音频放完的时间。
    head: Instant,
    written_to: u64,
    broken: bool,
    keepalive: Option<Keepalive>,
}

/// 写入端连续失败多少次算坏了。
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
            // 把已经排队的命令一次处理完,再推进写入。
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
        self.sink = None; // 丢弃写入端,没放完的音频随之丢掉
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
                // 写不进去时这一块丢掉(`write` 里已经标记 broken,之后不再等它放完)。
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

    /// 写一块到写入端;写入端没有就创建。失败返回假(连续失败几次就标记坏了)。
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
        let pid = k.child.as_ref().expect("起来了").id();
        k.ensure();
        k.ensure();
        assert_eq!(k.child.as_ref().map(|c| c.id()), Some(pid), "活着的不重起");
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
        assert!(k.child.is_none(), "刚发现它死了:先退避,不马上重起");
        assert_eq!(k.failures, 1);
        k.next_try = Instant::now();
        k.ensure();
        let new = k.child.as_ref().expect("退避之后重起").id();
        assert_ne!(new, old);
    }

    #[test]
    fn keepalive_is_killed_with_its_owner() {
        let mut k = Keepalive::new(sleeper());
        k.ensure();
        let pid = k.child.as_ref().unwrap().id();
        assert!(alive(pid));
        drop(k);
        assert!(!alive(pid), "丢弃时杀掉并收尸");
    }

    #[test]
    fn keepalive_with_a_missing_program_backs_off_and_does_not_panic() {
        let mut k = Keepalive::new(KeepaliveCommand { argv: vec!["/nonexistent/pinshuo-pacat".into()], env: Vec::new() });
        k.ensure();
        assert!(k.child.is_none());
        assert_eq!(k.failures, 1);
        k.ensure();
        assert_eq!(k.failures, 1, "退避期间不重试");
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
        assert!(a.push(0, &[1, 2, 3, 4], now).is_empty(), "整块重复");
        assert_eq!(bytes(&a.push(2, &[3, 4, 5, 6], now)), vec![5, 6], "只取没给过的后半");
        assert_eq!(a.expected(), 6);
    }

    #[test]
    fn a_gap_is_skipped_only_after_it_has_waited_long_enough() {
        let mut a = asm();
        let start = t0();
        assert!(a.push(6, &[7, 8], start).is_empty());
        assert!(a.tick(start + Duration::from_millis(400)).is_empty(), "还没等够");
        let out = a.tick(start + Duration::from_millis(500));
        assert_eq!(out, vec![(6, vec![7, 8])]);
        assert_eq!(a.expected(), 8);
    }

    #[test]
    fn progress_restarts_the_gap_timer() {
        let mut a = asm();
        let start = t0();
        assert!(a.push(10, &[9, 9], start).is_empty());
        // 400 ms 时前面补上一块,但仍差一截:计时重来。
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

    // ---- 写入线程:假的写入端,速度调快 ----

    #[derive(Default)]
    struct Played {
        /// 每个写入端实例(重建一次换一个)收到的全部字节。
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
            bytes_per_sec: 32_000_000, // 千倍速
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
            assert!(Instant::now() < deadline, "等不到:{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn pcm(tag: u8, len: usize) -> Vec<u8> {
        vec![tag; len]
    }

    fn open(a: &AudioInput, session: &str) -> (u64, tokio_mpsc::Receiver<Result<SpeechAudioOut, Status>>) {
        let (tx, rx) = tokio_mpsc::channel(8);
        let id = a.open(session, 0, tx).expect("打开流");
        (id, rx)
    }

    #[test]
    fn pushed_audio_reaches_the_sink_in_offset_order_and_drains_after_end() {
        let (a, played) = input(fast());
        a.begin("s");
        let (id, _rx) = open(&a, "s");
        assert!(a.active("s"));
        assert!(!a.drained("s"), "还没有 end,不算放完");
        // 乱序到达:第二块先到。
        a.chunk("s", id, 3200, pcm(2, 3200));
        a.chunk("s", id, 0, pcm(1, 3200));
        a.chunk("s", id, 6400, pcm(3, 1600));
        a.end("s", id, 8000);
        wait_for("放完", || a.drained("s"));
        let sinks = lock(&played.sinks);
        assert_eq!(sinks.len(), 1);
        let mut want = pcm(1, 3200);
        want.extend(pcm(2, 3200));
        want.extend(pcm(3, 1600));
        assert_eq!(sinks[0], want);
    }

    #[test]
    fn drain_follows_real_time_pacing() {
        // 真实速度:3200 字节(100 ms)的块,放完要等一会儿,不能一收到 end 就算放完。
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
        wait_for("放完", || a.drained("s"));
        assert!(started.elapsed() >= Duration::from_millis(380), "400 ms 的音频不应更快放完:{:?}", started.elapsed());
    }

    #[test]
    fn replay_asks_the_gateway_and_restarts_the_sink_from_the_top() {
        let (a, played) = input(fast());
        a.begin("s");
        let (id, mut rx) = open(&a, "s");
        a.chunk("s", id, 0, pcm(1, 3200));
        wait_for("第一块写出", || lock(&played.sinks).first().is_some_and(|s| s.len() == 3200));

        assert!(a.replay("s"), "有流,重发请求发出去了");
        let asked = rx.try_recv().expect("反向流里有 replay").expect("不是错误");
        assert_eq!(asked.msg, Some(OutMsg::Replay(SpeechAudioReplay { from_offset: 0 })));
        assert!(!a.drained("s"), "重发之后要重新放");

        // 暂停写,直到 resume。迟到的实时块(偏移 3200)比重发的 0 号块先到。
        a.chunk("s", id, 3200, pcm(2, 3200));
        a.chunk("s", id, 0, pcm(1, 3200));
        a.chunk("s", id, 3200, pcm(2, 3200));
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(lock(&played.sinks).len(), 1, "resume 之前不写新的写入端");
        a.resume("s");
        a.end("s", id, 6400);
        wait_for("重放完", || a.drained("s"));
        let sinks = lock(&played.sinks);
        assert_eq!(sinks.len(), 2, "重发时写入端重建了一次");
        let mut want = pcm(1, 3200);
        want.extend(pcm(2, 3200));
        assert_eq!(sinks[1], want, "新的写入端从头收到整段,各块只有一份");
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
        a.chunk("s", old, 0, pcm(9, 3200)); // 旧流迟到的块
        a.chunk("s", new, 0, pcm(1, 3200));
        a.end("s", old, 1); // 旧流的 end 也不算
        a.end("s", new, 3200);
        wait_for("放完", || a.drained("s"));
        assert_eq!(lock(&played.sinks)[0], pcm(1, 3200));
    }

    #[test]
    fn finish_drops_unplayed_audio_and_later_chunks_are_ignored() {
        let cfg = AudioConfig {
            start_delay: Duration::from_secs(10), // 一直不写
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
        assert!(a.drained("s"), "会话不在了,没什么可等的");
    }

    #[test]
    fn a_broken_sink_does_not_make_the_release_wait() {
        let factory: SinkFactory = Box::new(|| Err(io::Error::new(io::ErrorKind::NotFound, "没有 pacat")));
        let a = AudioInput::new(fast(), factory);
        a.begin("s");
        let (id, _rx) = open(&a, "s");
        a.chunk("s", id, 0, pcm(1, 3200));
        a.end("s", id, 3200);
        wait_for("判定写入端坏了并且不再等", || a.drained("s"));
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
        // Gateway 的缓存只剩 6400 之后:从 6400 开始重发。
        a.chunk("s", id, 6400, pcm(2, 3200));
        a.resume("s");
        a.end("s", id, 9600);
        wait_for("空洞等够后跳过并放完", || a.drained("s"));
        let sinks = lock(&played.sinks);
        assert_eq!(sinks.last().unwrap(), &pcm(2, 3200));
    }
}
