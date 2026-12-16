//! 音频输入(决策 0045):Gateway 把一段语音的音频经 `SpeechAudio` 推来,这里按偏移整理好,
//! 用识别服务的 `speech.audio` 方法按序交给它(服务不再自己用 `parec` 录麦克风)。
//!
//! - 每段语音一个转发任务,自己持有一条到服务的连接(不占语音会话的那条连接,轮询和松开不被音频堵住)。
//! - 偏移为准:重复、重叠的块只送一次;偏移空洞等 [`GAP_WAIT`] 之后跳过。
//! - 松开要等音频送完:`speech.release` 之后服务立刻停止录音并识别,所以 [`AudioLink::wait_done`] 等到 `end` 之后的
//!   音频全部送进服务(或超过 `audio_drain_max`)才让松开继续。
//! - 音频只在内存里,不落盘,不写日志。
//!
//! 数据在 JSON 行里用 base64 传:每条最多 [`PART`] 字节原始音频,编码后不超过服务的单行上限。

use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use pinshuo_audio_input::{Assembler, AudioStreamHandler, ReplayTx};
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::remote::{Conn, Reply};

/// 一条 `speech.audio` 带的原始音频上限(字节,偶数)。base64 之后约 4000 字符,低于服务的单行上限。
const PART: usize = 3000;
/// 偏移空洞最多等多久。
pub const GAP_WAIT: Duration = Duration::from_millis(500);
/// 等不到的块最多暂存多少字节。
const MAX_PENDING: usize = 4 << 20;
/// 没有新消息时,多久检查一次空洞。
const TICK: Duration = Duration::from_millis(50);

enum Cmd {
    /// 流打开:从这个偏移开始(Gateway 的缓存可能不是从 0 开始)。
    Open { start: u64 },
    Chunk { offset: u64, pcm: Vec<u8> },
    End,
    Stop,
}

#[derive(Default)]
struct Streams {
    next: u64,
    current: Option<u64>,
}

/// 一段语音的音频通道。随 `Active` 一起丢弃时,转发任务结束。
pub(crate) struct AudioLink {
    pub(crate) session_id: String,
    tx: mpsc::UnboundedSender<Cmd>,
    done: watch::Receiver<bool>,
    streams: StdMutex<Streams>,
    task: StdMutex<Option<JoinHandle<()>>>,
    opened: std::sync::atomic::AtomicBool,
}

impl AudioLink {
    /// 开始转发。`conn` 是专用于音频的连接,`remote` 是服务给的会话号。
    pub(crate) fn start(session_id: String, remote: u64, conn: Conn) -> Arc<Self> {
        let (tx, rx) = mpsc::unbounded_channel();
        let (done_tx, done) = watch::channel(false);
        let task = tokio::spawn(forward(conn, remote, rx, done_tx));
        Arc::new(Self {
            session_id,
            tx,
            done,
            streams: StdMutex::new(Streams::default()),
            task: StdMutex::new(Some(task)),
            opened: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Gateway 开过音频流了吗。没开过(旧 Gateway)就没有什么可等的。
    pub(crate) fn was_opened(&self) -> bool {
        self.opened.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 等到音频送完(`end` 之后没有空洞),最多等 `max`。返回是否送完。
    pub(crate) async fn wait_done(&self, max: Duration) -> bool {
        let mut done = self.done.clone();
        tokio::time::timeout(max, async move {
            while !*done.borrow_and_update() {
                if done.changed().await.is_err() {
                    break; // 转发任务已经结束
                }
            }
        })
        .await
        .is_ok()
    }

    /// 让转发任务收尾并等它结束(最多 `max`)。
    pub(crate) async fn stop(&self, max: Duration) {
        let _ = self.tx.send(Cmd::Stop);
        let task = self.task.lock().ok().and_then(|mut t| t.take());
        if let Some(task) = task {
            let _ = tokio::time::timeout(max, task).await;
        }
    }

    fn streams(&self) -> std::sync::MutexGuard<'_, Streams> {
        self.streams.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Drop for AudioLink {
    fn drop(&mut self) {
        // 通道随发送端一起关闭,转发任务看到后退出;没来得及收尾的任务直接放弃。
        let _ = self.tx.send(Cmd::Stop);
    }
}

/// 转发任务:收命令,整理偏移,按序送进服务。
async fn forward(
    mut conn: Conn,
    remote: u64,
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    done_tx: watch::Sender<bool>,
) {
    let mut asm = Assembler::new(0, GAP_WAIT, MAX_PENDING);
    let mut ended = false;
    'outer: loop {
        let cmd = match tokio::time::timeout(TICK, rx.recv()).await {
            Ok(Some(cmd)) => Some(cmd),
            Ok(None) => break,
            Err(_) => None,
        };
        let now = Instant::now();
        let pieces = match cmd {
            Some(Cmd::Stop) => break,
            Some(Cmd::Open { start }) => {
                asm.reset(start);
                Vec::new()
            }
            Some(Cmd::Chunk { offset, pcm }) => asm.push(offset, &pcm, now),
            Some(Cmd::End) => {
                ended = true;
                asm.tick(now)
            }
            None => asm.tick(now),
        };
        for (_, data) in pieces {
            for part in data.chunks(PART) {
                let params = json!({ "data": base64(part) });
                match conn.call_with("speech.audio", Some(remote), Some(params)).await {
                    Ok(Reply::Ok(_)) => {}
                    // 服务拒绝(会话已结束)或连接断了:不再转发,松开时不必再等。
                    _ => break 'outer,
                }
            }
        }
        if ended && !asm.has_gap() {
            let _ = done_tx.send(true);
        }
    }
    let _ = done_tx.send(true);
}

impl AudioStreamHandler for crate::Service {
    fn open(&self, session: &str, start_offset: u64, _replay: ReplayTx) -> Result<u64, &'static str> {
        let link = self.audio_link().ok_or("没有进行中的语音会话")?;
        if link.session_id != session {
            return Err("没有这个语音会话");
        }
        let mut streams = link.streams();
        streams.next += 1;
        let id = streams.next;
        streams.current = Some(id);
        link.opened.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = link.tx.send(Cmd::Open { start: start_offset });
        Ok(id)
    }

    fn chunk(&self, session: &str, stream: u64, offset: u64, pcm: Vec<u8>) {
        if let Some(link) = self.current_link(session, stream) {
            let _ = link.tx.send(Cmd::Chunk { offset, pcm });
        }
    }

    fn end(&self, session: &str, stream: u64, _total: u64) {
        if let Some(link) = self.current_link(session, stream) {
            let _ = link.tx.send(Cmd::End);
        }
    }

    fn close_stream(&self, session: &str, stream: u64) {
        if let Some(link) = self.audio_link() {
            if link.session_id == session {
                let mut streams = link.streams();
                if streams.current == Some(stream) {
                    streams.current = None;
                }
            }
        }
    }
}

impl crate::Service {
    fn current_link(&self, session: &str, stream: u64) -> Option<Arc<AudioLink>> {
        let link = self.audio_link()?;
        let current = link.streams().current;
        (link.session_id == session && current == Some(stream)).then_some(link)
    }
}

/// 标准 base64(带填充)。音频块很小,自己写一个比多引入一个依赖省事。
pub(crate) fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for group in data.chunks(3) {
        let b = [group[0], *group.get(1).unwrap_or(&0), *group.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if group.len() > 1 { TABLE[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if group.len() > 2 { TABLE[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::base64;

    #[test]
    fn base64_matches_the_standard_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn one_part_stays_under_the_service_line_limit() {
        let encoded = base64(&vec![0xff; super::PART]);
        assert!(encoded.len() + 80 < 4096, "{}", encoded.len());
    }
}
