//! Input level (the data source for the volume meter).
//!
//! The recognition service records on its own and does not report volume outward, and the bridge protocol has no such field. So the level comes from a separate reader:
//! during recording a child process is started (in the container it is `parec` by default, reading the same microphone through the mounted PulseAudio or PipeWire socket;
//! the sound server allows several readers). It reads raw 16-bit little-endian mono audio in fixed-size chunks and converts each chunk's peak to a value from 0 to 1.
//!
//! - Only the most recent value is kept. Audio samples are never written to disk, forwarded or logged; the bytes read here are discarded once their peak is computed.
//! - The child process starts with the speech session and ends with it (killed and reaped when the `LevelMeter` is dropped). If no child process can be obtained (command missing, socket unreachable)
//!   recognition is unaffected: the session has no level, and `SpeechLevel` returns ENGINE_UNAVAILABLE.
//! - This reader and the engine read the same microphone, but it does not guarantee to hear exactly what the engine hears (for example the engine's own gain);
//!   it is only used to draw the volume meter and must not be used to decide whether someone is speaking.

use std::ffi::OsString;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

/// Bytes read per call. At 16-bit mono 8 kHz, 640 bytes is 40 ms, enough to keep the meter smooth.
const CHUNK_BYTES: usize = 640;

/// The level reader of one session. Dropping it kills the child process and aborts the read task.
pub(crate) struct LevelMeter {
    latest: Arc<AtomicU32>,
    task: JoinHandle<()>,
    // The child is held only for kill_on_drop; the read task has taken its stdout.
    _child: Child,
}

impl std::fmt::Debug for LevelMeter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LevelMeter").finish_non_exhaustive()
    }
}

impl LevelMeter {
    /// Start the reader. The command is "program args…" and its standard output is raw s16le mono audio. Returns `None` if it cannot start.
    pub(crate) fn spawn(command: &[OsString]) -> Option<Self> {
        let (program, args) = command.split_first()?;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?;
        let latest = Arc::new(AtomicU32::new(0f32.to_bits()));
        let sink = Arc::clone(&latest);
        let task = tokio::spawn(async move {
            let mut buf = vec![0u8; CHUNK_BYTES];
            loop {
                // Compute once a full chunk has been read. At end of stream (child exited) stop; the level holds its last value and then drops to zero.
                if stdout.read_exact(&mut buf).await.is_err() {
                    sink.store(0f32.to_bits(), Ordering::Relaxed);
                    return;
                }
                sink.store(level_of(&buf).to_bits(), Ordering::Relaxed);
            }
        });
        Some(Self {
            latest,
            task,
            _child: child,
        })
    }

    /// Level of the latest chunk, 0 to 1.
    pub(crate) fn level(&self) -> f32 {
        f32::from_bits(self.latest.load(Ordering::Relaxed))
    }
}

impl Drop for LevelMeter {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Level of one chunk of s16le samples: the peak divided by full scale, then a square root as a perceptual mapping (loudness is roughly logarithmic to the ear,
/// so a linear peak would make normal speech fill only a small part of the meter), clamped to 0 to 1.
pub(crate) fn level_of(chunk: &[u8]) -> f32 {
    let peak = chunk
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs())
        .max()
        .unwrap_or(0);
    (peak as f32 / 32768.0).sqrt().clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(values: &[i16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn silence_is_zero_and_full_scale_is_one() {
        assert_eq!(level_of(&samples(&[0, 0, 0])), 0.0);
        assert_eq!(level_of(&samples(&[i16::MIN])), 1.0);
        assert_eq!(level_of(&samples(&[i16::MAX])).round(), 1.0);
    }

    #[test]
    fn the_peak_decides_not_the_last_sample() {
        let a = level_of(&samples(&[100, -8192, 50, 3]));
        assert!((a - 0.5).abs() < 0.01, "{a}");
    }

    #[test]
    fn an_empty_or_odd_chunk_does_not_panic() {
        assert_eq!(level_of(&[]), 0.0);
        assert_eq!(level_of(&[0x12]), 0.0);
    }
}
