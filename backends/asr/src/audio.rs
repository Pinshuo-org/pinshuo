//! Audio input (decision 0045): the Gateway pushes one utterance's audio through `SpeechAudio`; here it is put in order by offset,
//! and handed to the recognition service in order through its `speech.audio` method (the service no longer records the microphone itself with `parec`).
//!
//! - One forwarding task per utterance, holding its own connection to the service (not the connection that carries the speech session, so polling and release are not blocked by audio).
//! - The offset is authoritative: repeated or overlapping chunks are sent only once; an offset gap is skipped after [`GAP_WAIT`].
//! - Release waits for the audio to finish: after `speech.release` the service stops recording and recognizes at once, so [`AudioLink::wait_done`] waits until the audio after `end`
//!   has all been sent to the service (or `audio_drain_max` is exceeded) before release proceeds.
//! - Audio stays in memory only; it is never written to disk or logged.
//!
//! Data travels in the JSON lines as base64: each message carries at most [`PART`] bytes of raw audio, so the encoded line stays within the service's single-line limit.

use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use pinshuo_audio_input::{Assembler, AudioStreamHandler, ReplayTx};
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::remote::{Conn, Reply};

/// Upper bound on the raw audio in one `speech.audio` message (bytes, even). After base64 it is about 4000 characters, below the service's single-line limit.
const PART: usize = 3000;
/// How long to wait at most for an offset gap.
pub const GAP_WAIT: Duration = Duration::from_millis(500);
/// How many bytes of out-of-order chunks may be held back at most.
const MAX_PENDING: usize = 4 << 20;
/// How often to check for gaps when no new message arrives.
const TICK: Duration = Duration::from_millis(50);

enum Cmd {
    /// Stream opened: start from this offset (the Gateway's buffer may not start at 0).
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

/// The audio channel of one utterance. Dropping it together with `Active` ends the forwarding task.
pub(crate) struct AudioLink {
    pub(crate) session_id: String,
    tx: mpsc::UnboundedSender<Cmd>,
    done: watch::Receiver<bool>,
    streams: StdMutex<Streams>,
    task: StdMutex<Option<JoinHandle<()>>>,
    opened: std::sync::atomic::AtomicBool,
}

impl AudioLink {
    /// Start forwarding. `conn` is the connection dedicated to audio; `remote` is the session id given by the service.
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

    /// Has the Gateway opened an audio stream? If not (an older Gateway), there is nothing to wait for.
    pub(crate) fn was_opened(&self) -> bool {
        self.opened.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Wait until the audio has been sent (no gap after `end`), for at most `max`. Returns whether it was all sent.
    pub(crate) async fn wait_done(&self, max: Duration) -> bool {
        let mut done = self.done.clone();
        tokio::time::timeout(max, async move {
            while !*done.borrow_and_update() {
                if done.changed().await.is_err() {
                    break; // the forwarding task has already ended
                }
            }
        })
        .await
        .is_ok()
    }

    /// Let the forwarding task wrap up and wait for it to finish (at most `max`).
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
        // The channel closes together with the sender; the forwarding task exits when it sees that. A task that has not wrapped up in time is simply abandoned.
        let _ = self.tx.send(Cmd::Stop);
    }
}

/// Forwarding task: receives commands, orders the offsets, and sends them in order to the service.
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
                    // The service refused (session ended) or the connection dropped: stop forwarding; release need not wait again.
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
        let link = self.audio_link().ok_or("no speech session in progress")?;
        if link.session_id != session {
            return Err("no such speech session");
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

/// Standard base64 (with padding). Audio chunks are small, so writing one ourselves is simpler than adding a dependency.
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
