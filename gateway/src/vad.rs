//! Splits a continuous microphone stream into sentences at pauses (continuous dictation, decision 0078).
//!
//! Energy only: the level of each 20 ms frame against a noise floor, which is the quietest 100 ms of the last few seconds. Speech has dips between words and pauses between sentences, a fan or a hum does not,
//! so the floor settles on the background and a constant noise stops counting as speech within [`FLOOR_BLOCKS`] blocks. All timing is counted in samples, never wall time, so it is deterministic.
//!
//! Privacy: audio stays in memory; nothing here logs.

use std::collections::VecDeque;

/// One frame: 20 ms of 16 kHz s16le mono.
pub(crate) const FRAME_BYTES: usize = 640;
const FRAME_MS: u64 = 20;
/// Audio kept from before the first loud frame, so a soft first syllable is not cut off.
const PRE_ROLL_FRAMES: usize = 15; // 300 ms
/// A sentence starts when this many of the last [`START_WINDOW`] frames are loud.
const START_LOUD: usize = 3;
const START_WINDOW: usize = 5;
/// A sound with fewer loud frames than this is a click or a knock, not a sentence.
const CONFIRM_LOUD: usize = 10; // 200 ms
/// Quiet frames kept at the end of a sentence; the rest of the pause is dropped.
const TAIL_FRAMES: usize = 15;
/// The noise floor is the quietest 100 ms block among this many.
const FLOOR_BLOCKS: usize = 50; // 5 s
const BLOCK_FRAMES: usize = 5;
/// Levels below these are silence whatever the floor says (full scale is 1.0; 0.012 is about -38 dBFS).
const MIN_START: f32 = 0.012;
const MIN_END: f32 = 0.008;

#[derive(Debug, Clone, Copy)]
pub(crate) struct VadConfig {
    /// A sentence ends after this much quiet.
    pub pause_ms: u64,
    /// A sentence is cut here even without a pause: engines take a limited length per utterance.
    pub max_sentence_ms: u64,
}

/// What the stream is doing, in order. `Audio` belongs to the sentence opened by the last `Start`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum VadEvent {
    /// A sentence is confirmed. Its first audio (pre-roll included) follows as `Audio`.
    Start,
    Audio(Vec<u8>),
    /// The sentence is complete.
    End,
}

#[derive(Debug, Default)]
enum Phase {
    #[default]
    Quiet,
    /// Loud frames seen but not yet enough to call it a sentence: held, not given out.
    Maybe { held: Vec<u8>, loud: usize, quiet: usize },
    Speaking { quiet: usize, frames: u64, held: Vec<u8> },
}

#[derive(Debug)]
pub(crate) struct Vad {
    pause_frames: usize,
    max_frames: u64,
    phase: Phase,
    pre_roll: VecDeque<Vec<u8>>,
    recent_loud: VecDeque<bool>,
    blocks: VecDeque<f32>,
    block_sum: f32,
    block_len: usize,
    partial: Vec<u8>,
}

/// Root mean square of one s16le frame, 0 to 1.
fn rms(frame: &[u8]) -> f32 {
    let samples = frame.len() / 2;
    if samples == 0 {
        return 0.0;
    }
    let sum: f64 = frame.chunks_exact(2).map(|b| f64::from(i16::from_le_bytes([b[0], b[1]])).powi(2)).sum();
    ((sum / samples as f64).sqrt() / 32768.0) as f32
}

impl Vad {
    pub(crate) fn new(config: VadConfig) -> Self {
        Self {
            pause_frames: (config.pause_ms / FRAME_MS).max(1) as usize,
            max_frames: (config.max_sentence_ms / FRAME_MS).max(1),
            phase: Phase::Quiet,
            pre_roll: VecDeque::new(),
            recent_loud: VecDeque::new(),
            blocks: VecDeque::new(),
            block_sum: 0.0,
            block_len: 0,
            partial: Vec::new(),
        }
    }

    /// Whether a sentence is open (confirmed and not ended).
    pub(crate) fn speaking(&self) -> bool {
        matches!(self.phase, Phase::Speaking { .. })
    }

    pub(crate) fn push(&mut self, pcm: &[u8], out: &mut Vec<VadEvent>) {
        self.partial.extend_from_slice(pcm);
        let whole = self.partial.len() / FRAME_BYTES * FRAME_BYTES;
        let data: Vec<u8> = self.partial.drain(..whole).collect();
        for frame in data.chunks_exact(FRAME_BYTES) {
            self.frame(frame, out);
        }
    }

    /// Closes an open sentence (dictation is being switched off).
    pub(crate) fn flush(&mut self, out: &mut Vec<VadEvent>) {
        match std::mem::take(&mut self.phase) {
            Phase::Speaking { .. } => out.push(VadEvent::End),
            // Too short to be sure, but the person switched off right after it: a short word such as "好" must not vanish.
            Phase::Maybe { held, loud, .. } if loud >= START_LOUD * 2 => {
                out.push(VadEvent::Start);
                out.push(VadEvent::Audio(held));
                out.push(VadEvent::End);
            }
            _ => {}
        }
        self.partial.clear();
        self.pre_roll.clear();
        self.recent_loud.clear();
    }

    fn floor(&mut self, level: f32) -> f32 {
        self.block_sum += level;
        self.block_len += 1;
        if self.block_len == BLOCK_FRAMES {
            self.blocks.push_back(self.block_sum / BLOCK_FRAMES as f32);
            if self.blocks.len() > FLOOR_BLOCKS {
                self.blocks.pop_front();
            }
            self.block_sum = 0.0;
            self.block_len = 0;
        }
        self.blocks.iter().copied().fold(None, |least: Option<f32>, b| Some(least.map_or(b, |l| l.min(b)))).unwrap_or(0.0)
    }

    fn frame(&mut self, frame: &[u8], out: &mut Vec<VadEvent>) {
        let level = rms(frame);
        let floor = self.floor(level);
        let loud = level >= (floor * 3.0).max(MIN_START);
        let audible = level >= (floor * 2.0).max(MIN_END);
        match &mut self.phase {
            Phase::Quiet => {
                self.recent_loud.push_back(loud);
                if self.recent_loud.len() > START_WINDOW {
                    self.recent_loud.pop_front();
                }
                self.pre_roll.push_back(frame.to_vec());
                if self.pre_roll.len() > PRE_ROLL_FRAMES {
                    self.pre_roll.pop_front();
                }
                let count = self.recent_loud.iter().filter(|l| **l).count();
                if count >= START_LOUD {
                    let held = self.pre_roll.drain(..).flatten().collect();
                    self.recent_loud.clear();
                    self.phase = Phase::Maybe { held, loud: count, quiet: 0 };
                }
            }
            Phase::Maybe { held, loud: count, quiet } => {
                held.extend_from_slice(frame);
                if loud {
                    *count += 1;
                    *quiet = 0;
                } else {
                    *quiet += 1;
                }
                if *count >= CONFIRM_LOUD {
                    let held = std::mem::take(held);
                    let frames = (held.len() / FRAME_BYTES) as u64;
                    self.phase = Phase::Speaking { quiet: 0, frames, held: Vec::new() };
                    out.push(VadEvent::Start);
                    out.push(VadEvent::Audio(held));
                } else if *quiet >= PRE_ROLL_FRAMES {
                    self.phase = Phase::Quiet;
                }
            }
            Phase::Speaking { quiet, frames, held } => {
                *frames += 1;
                if audible {
                    // The pause was inside the sentence after all: what was held back goes out first.
                    let mut data = std::mem::take(held);
                    data.extend_from_slice(frame);
                    *quiet = 0;
                    out.push(VadEvent::Audio(data));
                } else {
                    *quiet += 1;
                    if *quiet <= TAIL_FRAMES {
                        out.push(VadEvent::Audio(frame.to_vec()));
                    } else {
                        held.extend_from_slice(frame);
                    }
                }
                if *quiet >= self.pause_frames {
                    self.phase = Phase::Quiet;
                    out.push(VadEvent::End);
                } else if *frames >= self.max_frames {
                    // No pause for too long: cut here and go straight on with the next sentence.
                    self.phase = Phase::Speaking { quiet: 0, frames: 0, held: Vec::new() };
                    out.push(VadEvent::End);
                    out.push(VadEvent::Start);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ms` of a square wave of the given amplitude.
    fn tone(ms: u64, amplitude: i16) -> Vec<u8> {
        (0..ms * 16).flat_map(|i| (if (i / 20) % 2 == 0 { amplitude } else { -amplitude }).to_le_bytes()).collect()
    }

    fn config() -> VadConfig {
        VadConfig { pause_ms: 900, max_sentence_ms: 30_000 }
    }

    /// Sentences as their audio lengths in milliseconds; an open one is included.
    fn sentences(vad: &mut Vad, pcm: &[u8], flush: bool) -> Vec<u64> {
        let mut out = Vec::new();
        // Uneven pieces, as a pipe delivers them.
        for piece in pcm.chunks(1001) {
            vad.push(piece, &mut out);
        }
        if flush {
            vad.flush(&mut out);
        }
        let mut found = Vec::new();
        for event in out {
            match event {
                VadEvent::Start => found.push(0),
                VadEvent::Audio(a) => *found.last_mut().expect("audio inside a sentence") += a.len() as u64 / 32,
                VadEvent::End => {}
            }
        }
        found
    }

    #[test]
    fn two_sentences_split_at_a_pause() {
        let pcm = [tone(500, 0), tone(1000, 8000), tone(1500, 0), tone(800, 8000), tone(1500, 0)].concat();
        let found = sentences(&mut Vad::new(config()), &pcm, false);
        assert_eq!(found.len(), 2, "{found:?}");
        // Pre-roll, speech, and a short tail; not the whole pause.
        assert!((1300..=1700).contains(&found[0]), "{found:?}");
        assert!((1100..=1500).contains(&found[1]), "{found:?}");
    }

    #[test]
    fn a_short_pause_stays_inside_one_sentence_and_nothing_is_dropped() {
        let pcm = [tone(500, 0), tone(600, 8000), tone(600, 0), tone(600, 8000), tone(1500, 0)].concat();
        let found = sentences(&mut Vad::new(config()), &pcm, false);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0] >= 2100, "{found:?}");
    }

    #[test]
    fn silence_and_clicks_make_no_sentence() {
        let pcm = [tone(2000, 0), tone(60, 20000), tone(2000, 0), tone(100, 20000), tone(1000, 0)].concat();
        assert!(sentences(&mut Vad::new(config()), &pcm, true).is_empty());
    }

    #[test]
    fn a_constant_noise_is_learnt_as_background() {
        // A hum for 8 s, then speech over it, then the hum again.
        let pcm = [tone(8000, 900), tone(1000, 9000), tone(2000, 900)].concat();
        let mut vad = Vad::new(config());
        let found = sentences(&mut vad, &pcm, false);
        assert!(!vad.speaking(), "the hum after the speech is quiet again: {found:?}");
        assert!(found.last().is_some_and(|ms| *ms < 2500), "{found:?}");
    }

    #[test]
    fn talking_without_a_pause_is_cut_at_the_limit() {
        let mut vad = Vad::new(VadConfig { pause_ms: 900, max_sentence_ms: 2000 });
        // Words with short gaps, never a pause long enough to end.
        let word = [tone(300, 8000), tone(100, 0)].concat();
        let pcm = [tone(500, 0), word.repeat(12)].concat();
        let found = sentences(&mut vad, &pcm, true);
        assert!(found.len() >= 3, "{found:?}");
        assert!(found.iter().all(|ms| *ms <= 2100), "{found:?}");
    }

    #[test]
    fn switching_off_closes_the_open_sentence_and_keeps_a_short_word() {
        let open = [tone(500, 0), tone(800, 8000)].concat();
        assert_eq!(sentences(&mut Vad::new(config()), &open, true).len(), 1);
        let short = [tone(500, 0), tone(140, 8000)].concat();
        assert_eq!(sentences(&mut Vad::new(config()), &short, true).len(), 1);
    }
}
