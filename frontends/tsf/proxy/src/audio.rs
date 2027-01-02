//! Where the proxy's recording comes from: the default microphone (Windows waveIn), or, for tests only, a WAV file fed at real speed.
//!
//! The test input is off unless the `voice-test-wav` file in the settings directory (or `PINSHUO_VOICE_TEST_WAV`) names a file; it goes through the same
//! path as the microphone. Nothing here writes audio anywhere or logs its content.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pinshuo_frontend_core::voice::{AudioSink, Recording};

use crate::log;

pub const TEST_WAV_ENV: &str = "PINSHUO_VOICE_TEST_WAV";
pub const TEST_WAV_FILE: &str = "voice-test-wav";

/// 20 ms of 16 kHz s16le mono.
const CHUNK: usize = 640;
const CHUNK_TIME: Duration = Duration::from_millis(20);

pub trait Microphone: Send + Sync {
    /// `None`: nothing can be recorded. Recording stops, and `sink` is dropped, before the drop of the returned value ends.
    fn start(&self, sink: AudioSink) -> Option<Box<dyn Recording>>;
}

/// A thread that feeds `sink` until the value is dropped.
pub(crate) struct Worker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub(crate) fn spawn(name: &str, run: impl FnOnce(&AtomicBool) + Send + 'static) -> Option<Worker> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::Builder::new().name(name.into()).spawn(move || run(&flag)).ok()?;
        Some(Worker { stop, thread: Some(thread) })
    }
}

impl Recording for Worker {}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The samples of a 16 kHz, 16-bit, mono PCM WAV file. The error names what is wrong, never the content.
pub fn wav_samples(file: &[u8]) -> Result<&[u8], &'static str> {
    if file.len() < 12 || &file[..4] != b"RIFF" || &file[8..12] != b"WAVE" {
        return Err("not a WAV file");
    }
    let mut at = 12;
    let mut format_ok = false;
    while at + 8 <= file.len() {
        let size = u32::from_le_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &file[at + 8..file.len().min((at + 8).saturating_add(size))];
        match &file[at..at + 4] {
            b"fmt " if body.len() >= 16 => {
                let u16_at = |i: usize| u16::from_le_bytes([body[i], body[i + 1]]);
                let rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
                // 1 is PCM, 0xfffe the extensible form some tools write for it.
                format_ok = matches!(u16_at(0), 1 | 0xfffe) && u16_at(2) == 1 && rate == 16_000 && u16_at(14) == 16;
                if !format_ok {
                    return Err("not 16 kHz 16-bit mono PCM");
                }
            }
            b"data" if format_ok => return Ok(&body[..body.len() & !1]),
            _ => {}
        }
        at = (at + 8).saturating_add(size + (size & 1));
    }
    Err("no audio data")
}

/// Feeds the file at real speed, then silence, as an open microphone would, until dropped.
pub fn play_wav(path: &Path, mut sink: AudioSink) -> Option<Box<dyn Recording>> {
    let file = match std::fs::read(path) {
        Ok(file) => file,
        Err(e) => {
            log::warn(&format!("test audio: cannot read the file ({})", e.kind()));
            return None;
        }
    };
    let samples = match wav_samples(&file) {
        Ok(samples) => samples.to_vec(),
        Err(e) => {
            log::warn(&format!("test audio: {e}"));
            return None;
        }
    };
    log::warn("test audio: recording from the test WAV file, not from the microphone");
    let worker = Worker::spawn("pinshuo-test-audio", move |stop| {
        let started = Instant::now();
        let mut chunks = samples.chunks(CHUNK);
        for n in 1u32.. {
            std::thread::sleep((started + CHUNK_TIME * n).saturating_duration_since(Instant::now()));
            if stop.load(Ordering::SeqCst) {
                return;
            }
            sink(chunks.next().unwrap_or(&[0; CHUNK]));
        }
    })?;
    Some(Box::new(worker))
}

fn test_wav() -> Option<PathBuf> {
    let named = std::env::var(TEST_WAV_ENV).ok().filter(|v| !v.trim().is_empty());
    let named = named.or_else(|| pinshuo_frontend_core::config_files::read_config_file(TEST_WAV_FILE))?;
    // One path per file; it may contain spaces.
    let line = named.lines().next().unwrap_or("").trim_start_matches('\u{feff}').trim();
    (!line.is_empty()).then(|| PathBuf::from(line))
}

/// The microphone, unless the test setting names a WAV file. The setting is read on every press.
#[derive(Default)]
pub struct SystemMicrophone;

impl Microphone for SystemMicrophone {
    fn start(&self, sink: AudioSink) -> Option<Box<dyn Recording>> {
        if let Some(path) = test_wav() {
            return play_wav(&path, sink);
        }
        #[cfg(windows)]
        {
            crate::wavein::start(sink)
        }
        #[cfg(not(windows))]
        {
            drop(sink);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn wav(rate: u32, channels: u16, data: &[u8]) -> Vec<u8> {
        let mut f = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0".to_vec();
        f.extend(channels.to_le_bytes());
        f.extend(rate.to_le_bytes());
        f.extend((rate * 2).to_le_bytes());
        f.extend([2, 0, 16, 0]);
        f.extend(b"LIST\x03\0\0\0abc\0data");
        f.extend((data.len() as u32).to_le_bytes());
        f.extend(data);
        f
    }

    #[test]
    fn reads_only_the_format_the_gateway_takes() {
        assert_eq!(wav_samples(&wav(16_000, 1, &[1, 2, 3, 4, 5])), Ok(&[1u8, 2, 3, 4][..]));
        assert!(wav_samples(&wav(44_100, 1, &[0, 0])).is_err());
        assert!(wav_samples(&wav(16_000, 2, &[0, 0])).is_err());
        assert!(wav_samples(b"RIFF").is_err());
    }

    #[test]
    fn feeds_the_file_then_silence_at_real_speed_and_drops_the_sink_on_stop() {
        let dir = std::env::temp_dir().join(format!("pinshuo-wav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.wav");
        std::fs::write(&path, wav(16_000, 1, &[7; CHUNK * 2])).unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let keep = heard.clone();
        let started = Instant::now();
        let recording = play_wav(&path, Box::new(move |pcm| keep.lock().unwrap().extend_from_slice(pcm))).unwrap();
        while heard.lock().unwrap().len() < CHUNK * 4 {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(started.elapsed() >= CHUNK_TIME * 4);
        drop(recording);
        assert_eq!(Arc::strong_count(&heard), 1, "the sink is gone when the drop returns");
        let heard = heard.lock().unwrap();
        assert!(heard[..CHUNK * 2].iter().all(|b| *b == 7) && heard[CHUNK * 2..].iter().all(|b| *b == 0));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
