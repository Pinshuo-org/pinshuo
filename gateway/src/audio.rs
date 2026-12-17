//! 语音音频:Gateway 统一采集麦克风,把一段语音的音频推给声明了 `audio-input` 的后端(决策 0045)。
//!
//! 一段语音(`speech::Segment`)至多有一个 [`SegmentAudio`]:
//! - [`Capture`]:起一个采集子进程(缺省 `parec`,16 kHz s16le 单声道),读它的标准输出写进 [`AudioBuffer`],同时算输入电平。
//! - [`AudioBuffer`]:内存里按会话字节偏移保存音频(偏移 0 是采集开始的位置),超过上限丢最早的。偏移只增不减。
//! - 每个声明了 `audio-input` 的引擎一个推送任务(`feed`):打开 `SpeechAudio` 双向流,发 `open`,按顺序发 `chunk`,
//!   松开时发 `end`;后端在反向流里发 `replay{from_offset}` 就把读指针拨回去,从缓存重发。
//! - 松开时先 [`SegmentAudio::finish`]:停止采集,等缓冲收尾,等每个推送任务把 `end` 发出去,然后调用方才发 `SpeechRelease`。
//! - 段结束(`SegmentAudio` 被丢弃)时推送任务被中止、采集进程被杀掉,缓存随之丢弃。
//!
//! 隐私:音频只在内存里,不落盘,不写日志。日志只记字节数、错误码和状态。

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

/// 每秒的音频字节数:16 kHz、16 位、单声道。
pub(crate) const BYTES_PER_SECOND: usize = 16_000 * 2;

/// 一个 `chunk` 最多这么多字节(100 毫秒)。
const CHUNK_BYTES: usize = BYTES_PER_SECOND / 10;

/// 松开时等采集收尾的上限。杀掉采集进程后管道里剩下的数据通常几毫秒就读完。
const DRAIN_LIMIT: Duration = Duration::from_millis(500);

/// 松开时等推送任务把 `end` 发出去的上限。超过就照常松开,后端按 `SpeechRelease` 结束。
const END_SENT_LIMIT: Duration = Duration::from_secs(1);

/// 采集设置,来自 `[gateway] speech_audio_command` 和 `speech_audio_max_secs`。
#[derive(Debug, Clone)]
pub(crate) struct AudioConfig {
    pub command: Vec<String>,
    pub max_bytes: usize,
}

impl AudioConfig {
    pub(crate) fn from_gateway(section: &crate::config::GatewaySection) -> Self {
        Self {
            command: section.speech_audio_command.clone(),
            max_bytes: section.speech_audio_max_secs as usize * BYTES_PER_SECOND,
        }
    }
}

// ---------------------------------------------------------------------------
// 缓冲
// ---------------------------------------------------------------------------

/// 一次读缓冲的结果。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Read {
    /// 从 `offset` 起的一块音频(`offset` 可能比要求的位置大:缓存已经丢掉了更早的部分)。
    Chunk { offset: u64, pcm: Vec<u8> },
    /// 现在没有新音频,采集还在进行。
    Pending,
    /// 全部读完,会话音频共 `total` 字节。
    End { total: u64 },
}

#[derive(Debug, Default)]
struct State {
    /// `data[0]` 的偏移。
    base: u64,
    data: Vec<u8>,
    /// 采集已经收尾时的总字节数。
    ended: Option<u64>,
}

/// 按会话偏移保存音频的内存缓冲,有上限。
#[derive(Debug)]
pub(crate) struct AudioBuffer {
    state: Mutex<State>,
    max_bytes: usize,
    /// 每次有新数据或收尾就加一,推送任务据此醒来。
    version: watch::Sender<u64>,
}

impl AudioBuffer {
    pub(crate) fn new(max_bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State::default()),
            // 上限至少容得下一块,并保持样本对齐。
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

    /// 追加音频。调用方保证长度是偶数(样本对齐)。超过上限时丢掉最早的部分。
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

    /// 采集收尾:不会再有新音频。重复调用无副作用。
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

    /// 缓存里最早的偏移。
    pub(crate) fn base(&self) -> u64 {
        self.lock().base
    }

    /// 到目前为止的总字节数(含已被上限丢掉的)。
    pub(crate) fn total(&self) -> u64 {
        let st = self.lock();
        st.base + st.data.len() as u64
    }

    /// 从 `cursor` 起读最多 `max` 字节(取偶数)。`cursor` 早于缓存最早的位置时从最早的位置读。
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
}

// ---------------------------------------------------------------------------
// 采集
// ---------------------------------------------------------------------------

/// 一段 s16le 音频的电平:峰值除以满幅再开平方做感知换算,限在 0 到 1(和 `backends/asr` 的电平读者一致)。
pub(crate) fn level_of(chunk: &[u8]) -> f32 {
    let peak = chunk
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs())
        .max()
        .unwrap_or(0);
    (peak as f32 / 32768.0).sqrt().clamp(0.0, 1.0)
}

/// 采集进程:读它的标准输出进缓冲。丢弃时中止读取任务(子进程随之被杀)。
#[derive(Debug)]
struct Capture {
    buffer: Arc<AudioBuffer>,
    level: Arc<AtomicU32>,
    stop: Arc<Notify>,
    task: JoinHandle<()>,
}

impl Capture {
    /// 起采集进程。起不来(命令不存在等)返回错误说明,不含音频。必须在 tokio 运行时里调用。
    fn start(config: &AudioConfig) -> Result<Self, String> {
        let (program, args) = config
            .command
            .split_first()
            .ok_or_else(|| "没有配置采集命令".to_string())?;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("采集命令起不来:{}", e.kind()))?;
        let mut stdout = child.stdout.take().ok_or_else(|| "采集命令没有标准输出".to_string())?;
        let buffer = AudioBuffer::new(config.max_bytes);
        let level = Arc::new(AtomicU32::new(0f32.to_bits()));
        let stop = Arc::new(Notify::new());
        let task = {
            let (buffer, level, stop) = (buffer.clone(), level.clone(), stop.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; CHUNK_BYTES];
                // 读到的字节数可能是奇数:多出的一个字节留到下一次,保证推进缓冲的总是整样本。
                let mut spare: Option<u8> = None;
                let push_samples = |bytes: &[u8], spare: &mut Option<u8>| {
                    let mut data = Vec::with_capacity(bytes.len() + 1);
                    data.extend(spare.take());
                    data.extend_from_slice(bytes);
                    if data.len() % 2 == 1 {
                        *spare = data.pop();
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
                    // 松开:杀掉采集,把管道里剩下的读完。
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
                    // 采集进程自己退出了。不收尾:引擎继续等,松开时再收尾。
                    eprintln!("pinshuo-gateway: 语音采集进程提前退出");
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

impl Drop for Capture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// ---------------------------------------------------------------------------
// 推送
// ---------------------------------------------------------------------------

/// 一个引擎的推送任务。丢弃时中止任务。
#[derive(Debug)]
struct Feeder {
    /// 引擎 id,只用来在日志里说明是哪一路。
    engine: String,
    task: JoinHandle<()>,
    /// 任务把 `end` 发出去之后变为真。
    end_sent: watch::Receiver<bool>,
}

impl Drop for Feeder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// 处理后端的一条反向消息:返回要拨到的读指针(`replay`),没有则 `None`。
fn handle_out(out: pinshuo_proto::engine::SpeechAudioOut) -> Option<u64> {
    match out.msg {
        Some(speech_audio_out::Msg::Replay(replay)) => Some(replay.from_offset),
        None => None,
    }
}

/// 推送任务:打开 `SpeechAudio` 流,把缓冲里的音频按顺序发给后端,处理 `replay`。后端关流或出错时静默结束。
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
            eprintln!("pinshuo-gateway: 后端打不开音频流 code={:?}", status.code());
            return;
        }
    };
    let mut updates = buffer.subscribe();
    let mut sent_end = false;
    loop {
        // 先收掉已经到了的 replay,再发数据。
        while let Some(message) = inbound.message().now_or_never() {
            match message {
                Ok(Some(out)) => {
                    if let Some(from) = handle_out(out) {
                        cursor = from;
                    }
                }
                _ => return, // 后端关了流或出错:不再推送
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
        // 等新音频,或后端的反向消息。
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
// 一段语音的音频
// ---------------------------------------------------------------------------

/// 一段语音的采集加各引擎的推送任务,挂在 `Segment::audio` 上。段结束丢弃它,采集和推送随之终止。
#[derive(Debug)]
pub(crate) struct SegmentAudio {
    capture: Capture,
    feeders: Vec<Feeder>,
}

impl SegmentAudio {
    /// 开始采集。起不来返回错误说明。必须在按下后端之前调用,这样偏移 0 不会晚于按下。
    pub(crate) fn start(config: &AudioConfig) -> Result<Self, String> {
        Ok(Self {
            capture: Capture::start(config)?,
            feeders: Vec::new(),
        })
    }

    /// 给一个引擎开推送任务。在它的 `SpeechPress` 成功之后调用。
    pub(crate) fn attach(&mut self, engine: &str, client: EngineServiceClient<Channel>, session_id: String) {
        let (sent_tx, sent_rx) = watch::channel(false);
        let task = tokio::spawn(feed(self.capture.buffer.clone(), client, session_id, sent_tx));
        self.feeders.push(Feeder {
            engine: engine.to_string(),
            task,
            end_sent: sent_rx,
        });
    }

    /// 当前输入电平,0 到 1。
    pub(crate) fn level(&self) -> f32 {
        f32::from_bits(self.capture.level.load(Ordering::Relaxed))
    }

    /// 松开:停止采集,等缓冲收尾,再等每个推送任务把 `end` 发出去。调用方在它返回之后才发 `SpeechRelease`。
    /// 重复调用无副作用。有上限,不会无限等:推送任务已经结束(后端关了流)的不等。
    /// 超时或提前结束时照常返回(调用方仍然发松开),但在日志里写明是哪一路、缓冲了多少字节;
    /// 日志只记引擎 id 和字节数,不含音频内容和识别文字。
    pub(crate) async fn finish(&self) {
        self.capture.stop.notify_one();
        let mut updates = self.capture.buffer.subscribe();
        let drained = tokio::time::timeout(DRAIN_LIMIT * 2, async {
            while !self.capture.buffer.is_finished() {
                if updates.changed().await.is_err() {
                    break;
                }
            }
        })
        .await
        .is_ok();
        if !drained {
            eprintln!(
                "pinshuo-gateway: 松开时采集没有在 {} 毫秒内收尾,已缓冲 {} 字节,照常松开",
                (DRAIN_LIMIT * 2).as_millis(),
                self.capture.buffer.total()
            );
        }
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
        // 逐路核对:`end` 没发出去的,要么是等超时了(任务还在),要么是任务提前结束了(后端关了流或出错)。
        let total = self.capture.buffer.total();
        for feeder in &self.feeders {
            if *feeder.end_sent.borrow() {
                continue;
            }
            if feeder.task.is_finished() {
                eprintln!(
                    "pinshuo-gateway: 引擎 {} 的音频推送在发出 end 之前就结束了(后端关了流或出错),已缓冲 {} 字节,照常松开",
                    feeder.engine, total
                );
            } else {
                eprintln!(
                    "pinshuo-gateway: 引擎 {} 的 end 没有在 {} 毫秒内发出,已缓冲 {} 字节,照常松开",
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
        // 收尾之后不再接受新数据。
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
        // 上限最少是一块(3200 字节),用比它大的数据撑过上限。
        let b = AudioBuffer::new(CHUNK_BYTES);
        b.push(&pcm(CHUNK_BYTES));
        b.push(&pcm(1000));
        assert_eq!(b.total(), CHUNK_BYTES as u64 + 1000);
        assert_eq!(b.base(), 1000);
        // 要求从 0 重发:从缓存里最早的位置给,offset 比要求的大。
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
    async fn the_capture_command_feeds_the_buffer_and_stops_on_request() {
        // 输出 6400 字节后 exec 成 sleep,保持管道开着,直到被停止。
        let config = AudioConfig {
            command: vec!["sh".into(), "-c".into(), "head -c 6400 /dev/zero; exec sleep 30".into()],
            max_bytes: 1 << 20,
        };
        let audio = SegmentAudio::start(&config).expect("sh 在测试环境里存在");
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
    async fn a_missing_capture_command_is_an_error_not_a_silent_engine() {
        let config = AudioConfig {
            command: vec!["/nonexistent/pinshuo-capture".into()],
            max_bytes: 1 << 20,
        };
        assert!(SegmentAudio::start(&config).is_err());
    }
}
