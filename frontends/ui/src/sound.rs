//! Voice prompt sounds: a short "start" tone when press-to-talk begins, and a "done" tone when the final text lands on screen.
//!
//! Approach and defaults taken from Taijie IME (`taijie-voice-hud`, `scripts/lib/prompt_sounds.py`):
//! - Nine timbres (woodblock is the default; also sine, drop, bell, bubble, marimba, tick, glass, soft-fifth), each with a start tone and a done tone:
//!   the start tone is higher or rising, the done tone lower or falling. The start tone must be short (at most 200 ms), because the microphone is open then and a longer tone would be recorded.
//! - Three volume levels (low 0.15, medium 0.30, high 0.50, as the fraction of full scale at the peak).
//! - On first use the WAV is synthesized and cached in `$XDG_CACHE_HOME/pinshuo/sounds` (the file name carries the timbre, a checksum of the recipe, and the volume);
//!   the same timbre and volume are not synthesized twice.
//! - Tries `pw-play`, `paplay`, `aplay -q` in turn; the child process is not waited for (a separate thread reaps it). If none exists or it fails, stay silent and carry on.
//! - On failure, cancel, or nothing heard, no sound plays (no input was made).
//! - Switches: the environment variable `PINSHUO_VOICE_SOUND`: `off` turns all off, `start` only the start tone, `done` only the done tone, anything else (including unset) turns all on;
//!   when the variable is unset, `~/.config/pinshuo/voice-sound-start` and `voice-sound-done` are checked (content `off` turns that one off; see `settings.rs`).
//!   The timbre and volume come from `voice-sound-style` and `voice-sound-volume` (written by the settings panel) and are reread before each playback, so a change takes effect at once.
//! - Preview (clicking a timbre or volume in the settings panel): `Preview` plays the start tone at the chosen volume, pauses briefly, then plays the done tone; it ignores the switches, and a new preview interrupts the old one.
//!
//! - Fork tick: a very short tone each time the pointer moves onto another reading in the fork view. `voice-sound-fork` picks its timbre or `off`
//!   (default `tick`); it follows the volume level at [`FORK_GAIN`], and `PINSHUO_VOICE_SOUND` set to `off`, `start` or `done` silences it too.
//!
//! Why the helper process plays it: the moment a Scene arrives is the moment the sound should play, so the frontend does not need one more message. The cost is that there is no sound when the helper process is unavailable
//! (the voice panel is not there either). This trade-off is recorded as S8 in `docs/ui-parity-taijie.md`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const SAMPLE_RATE: u32 = 44_100;
/// Default volume (Taijie's medium): the fraction of full scale at the peak.
pub const VOLUME: f64 = 0.30;
/// Default timbre.
pub const DEFAULT_STYLE: &str = "woodblock";
/// Default volume level.
pub const DEFAULT_VOLUME: &str = "medium";
/// Volume level names and their peak fractions.
pub const VOLUMES: [(&str, f64); 3] = [("low", 0.15), ("medium", 0.30), ("high", 0.50)];
/// Upper limit on the length of the start tone (seconds).
#[cfg(test)]
pub const START_MAX_SECONDS: f64 = 0.2;
/// Silence between the two sounds in a preview.
const PREVIEW_GAP: std::time::Duration = std::time::Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Start,
    Done,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Start => "start",
            Kind::Done => "done",
        }
    }
}

/// Overtones: (multiple of the fundamental, level).
type Partials = &'static [(f64, f64)];
const SINE: Partials = &[(1.0, 1.0)];
const SOFT: Partials = &[(1.0, 1.0), (2.0, 0.12)];
const BELL: Partials = &[(1.0, 1.0), (2.76, 0.45), (5.4, 0.2)];
const MARIMBA: Partials = &[(1.0, 1.0), (4.0, 0.35), (10.0, 0.08)];
const GLASS: Partials = &[(1.0, 1.0), (2.4, 0.3)];
const FIFTH: Partials = &[(1.0, 1.0), (3.0, 0.11), (5.0, 0.04)];

/// A sound is made of several parts played in sequence; the whole is scaled so the loudest sample equals the volume.
#[derive(Debug, Clone, Copy)]
enum Part {
    /// Tone: frequency in Hz, seconds, decay time constant (0 means no decay), overtones, pitch glide (start Hz, end Hz; frequency is ignored when gliding).
    Tone { freq: f64, secs: f64, decay: f64, partials: Partials, sweep: Option<(f64, f64)> },
    /// Tap: a damped sine plus a burst of noise (fixed seed, so it sounds the same each time).
    Click { freq: f64, secs: f64, decay: f64, noise: f64, seed: u64 },
    /// Silence.
    Gap(f64),
}

const fn tone(freq: f64, secs: f64, decay: f64, partials: Partials) -> Part {
    Part::Tone { freq, secs, decay, partials, sweep: None }
}
const fn sweep(from: f64, to: f64, secs: f64, decay: f64) -> Part {
    Part::Tone { freq: 0.0, secs, decay, partials: SINE, sweep: Some((from, to)) }
}
const fn click(freq: f64, secs: f64, decay: f64, noise: f64, seed: u64) -> Part {
    Part::Click { freq, secs, decay, noise, seed }
}

/// Timbre name, display name, start tone, done tone. The order is the order in the settings panel.
const STYLES: [(&str, &str, &[Part], &[Part]); 9] = [
    ("woodblock", "木鱼", &[click(900.0, 0.07, 0.014, 0.35, 1)], &[click(620.0, 0.09, 0.018, 0.35, 2)]),
    ("sine", "正弦", &[tone(660.0, 0.07, 0.0, SINE), tone(880.0, 0.09, 0.0, SINE)], &[tone(880.0, 0.07, 0.0, SINE), tone(587.0, 0.11, 0.0, SINE)]),
    ("drop", "水滴", &[tone(1175.0, 0.10, 0.035, SOFT)], &[tone(784.0, 0.14, 0.050, SOFT)]),
    (
        "bell",
        "钟琴",
        &[tone(1047.0, 0.07, 0.05, BELL), tone(1319.0, 0.13, 0.07, BELL)],
        &[tone(1319.0, 0.07, 0.05, BELL), tone(988.0, 0.20, 0.09, BELL)],
    ),
    ("bubble", "气泡", &[sweep(500.0, 1500.0, 0.08, 0.04)], &[sweep(1300.0, 450.0, 0.10, 0.05)]),
    (
        "marimba",
        "马林巴",
        &[tone(784.0, 0.06, 0.04, MARIMBA), tone(988.0, 0.10, 0.06, MARIMBA)],
        &[tone(988.0, 0.06, 0.04, MARIMBA), tone(659.0, 0.14, 0.08, MARIMBA)],
    ),
    (
        "tick",
        "轻点",
        &[click(2200.0, 0.03, 0.006, 0.5, 1)],
        &[click(2200.0, 0.03, 0.006, 0.5, 3), Part::Gap(0.04), click(1500.0, 0.03, 0.006, 0.5, 4)],
    ),
    ("glass", "玻璃", &[tone(1760.0, 0.12, 0.05, GLASS)], &[tone(1397.0, 0.28, 0.11, GLASS)]),
    (
        "soft-fifth",
        "五度",
        &[tone(523.0, 0.08, 0.0, FIFTH), tone(784.0, 0.10, 0.0, FIFTH)],
        &[tone(784.0, 0.08, 0.0, FIFTH), tone(523.0, 0.14, 0.0, FIFTH)],
    ),
];

/// Fork tick: (name, display name, tone). The order is the order in the settings panel, where `off` follows.
const FORK_STYLES: [(&str, &str, &[Part]); 5] = [
    ("tick", "轻点", &[click(2200.0, 0.03, 0.006, 0.5, 5)]),
    ("woodblock", "木鱼", &[click(900.0, 0.045, 0.010, 0.3, 6)]),
    ("drop", "水滴", &[tone(1175.0, 0.05, 0.015, SOFT)]),
    ("marimba", "马林巴", &[tone(988.0, 0.05, 0.020, MARIMBA)]),
    ("bubble", "气泡", &[sweep(700.0, 1400.0, 0.04, 0.02)]),
];
pub const DEFAULT_FORK_STYLE: &str = "tick";
pub const FORK_OFF: &str = "off";
/// The tick repeats during a sweep, so it is quieter than the start and done tones.
const FORK_GAIN: f64 = 0.6;
/// Ticks closer together than this are dropped, so a fast sweep does not pile up players.
const FORK_MIN_GAP: std::time::Duration = std::time::Duration::from_millis(45);

/// The values of `voice-sound-fork`: (name, display name), `off` last.
pub fn fork_styles() -> impl Iterator<Item = (&'static str, &'static str)> {
    FORK_STYLES.iter().map(|(name, label, _)| (*name, *label)).chain([(FORK_OFF, "关闭")])
}

fn fork_recipe(style: &str) -> Option<&'static [Part]> {
    FORK_STYLES.iter().find(|(name, ..)| *name == style).map(|(_, _, parts)| *parts)
}

/// All timbres: (name, display name).
pub fn styles() -> impl Iterator<Item = (&'static str, &'static str)> {
    STYLES.iter().map(|(name, label, _, _)| (*name, *label))
}

/// Peak fraction for a volume level name; None if unrecognized.
pub fn volume_level(name: &str) -> Option<f64> {
    VOLUMES.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

fn recipe(style: &str, kind: Kind) -> Option<&'static [Part]> {
    STYLES.iter().find(|(name, ..)| *name == style).map(|(_, _, start, done)| if kind == Kind::Start { *start } else { *done })
}

/// A deterministic pseudo-random number (the same seed sounds the same each time).
fn noise_source(seed: u64) -> impl FnMut() -> f64 {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

/// Unscaled samples of one part (about -1 to 1), faded in and out at both ends: tone 6 ms, tap 2 ms (keeps the attack sharp), no clicks.
fn part_samples(part: &Part) -> Vec<f64> {
    let rate = SAMPLE_RATE as f64;
    let (n, is_click) = match part {
        Part::Gap(secs) => return vec![0.0; (rate * secs) as usize],
        Part::Tone { secs, .. } => ((rate * secs) as usize, false),
        Part::Click { secs, .. } => ((rate * secs) as usize, true),
    };
    let mut out = vec![0.0; n];
    match *part {
        Part::Click { freq, decay, noise, seed, .. } => {
            let mut rnd = noise_source(seed);
            for (i, o) in out.iter_mut().enumerate() {
                let t = i as f64 / rate;
                let burst = rnd() * noise * (-t * 3.0 / decay).exp();
                *o = ((2.0 * std::f64::consts::PI * freq * t).sin() * (1.0 - noise) + burst) * (-t / decay).exp();
            }
        }
        Part::Tone { freq, decay, partials, sweep, .. } => {
            let mut phase = 0.0;
            for (i, o) in out.iter_mut().enumerate() {
                let f = match sweep {
                    Some((from, to)) => from * (to / from).powf(i as f64 / (n.max(2) - 1) as f64),
                    None => freq,
                };
                phase += 2.0 * std::f64::consts::PI * f / rate;
                let body: f64 = partials.iter().map(|(multiple, level)| level * (phase * multiple).sin()).sum();
                *o = body * if decay > 0.0 { (-(i as f64) / rate / decay).exp() } else { 1.0 };
            }
        }
        Part::Gap(_) => {}
    }
    if n > 0 {
        let fade = ((rate * if is_click { 0.002 } else { 0.006 }) as usize).clamp(1, (n / 2).max(1));
        for i in 0..fade.min(n) {
            out[i] *= i as f64 / fade as f64;
            out[n - 1 - i] *= i as f64 / fade as f64;
        }
    }
    out
}

/// 16-bit mono samples, the loudest one equal to `volume` times full scale. If `style` is unrecognized, the default timbre is used.
pub fn samples(kind: Kind, style: &str, volume: f64) -> Vec<i16> {
    scaled(recipe(style, kind).or_else(|| recipe(DEFAULT_STYLE, kind)).expect("default timbre must exist"), volume)
}

/// The parts in sequence, scaled so the loudest sample equals `volume` times full scale.
fn scaled(parts: &[Part], volume: f64) -> Vec<i16> {
    let raw: Vec<f64> = parts.iter().flat_map(part_samples).collect();
    let peak = raw.iter().fold(0.0f64, |m, x| m.max(x.abs()));
    if peak == 0.0 {
        return vec![0; raw.len()];
    }
    let scale = 32767.0 * volume / peak;
    raw.iter().map(|x| (x * scale) as i16).collect()
}

/// Checksum of the recipe (FNV-1a): if the recipe changes, the file name changes, so an old cached file is never used by mistake.
fn recipe_tag(parts: &[Part]) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for b in format!("{parts:?}").bytes() {
        hash = (hash ^ b as u32).wrapping_mul(0x0100_0193);
    }
    format!("{hash:08x}")
}

/// Bytes of a 16-bit mono WAV file.
pub fn wav_bytes(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Whether the value of `PINSHUO_VOICE_SOUND` allows this kind of sound.
pub fn enabled(kind: Kind, setting: Option<&str>) -> bool {
    match setting.map(str::trim) {
        Some("off") => false,
        Some("start") => kind == Kind::Start,
        Some("done") => kind == Kind::Done,
        _ => true,
    }
}

/// Whether to play a sound, and which, when the voice panel changes from the previous state to this one. The state is (phase, outcome); None when there is no voice panel.
/// phase: 1 recording, 2 recognizing, 3 finished; outcome: 1 has final text, anything else means no input.
pub fn cue(previous: Option<(i32, i32)>, next: Option<(i32, i32)>) -> Option<Kind> {
    let (phase, outcome) = next?;
    let was_phase = previous.map(|p| p.0);
    match phase {
        1 if was_phase != Some(1) => Some(Kind::Start),
        3 if outcome == 1 && !(was_phase == Some(3) && previous.map(|p| p.1) == Some(1)) => Some(Kind::Done),
        _ => None,
    }
}

/// Finds the player: `pw-play`, `paplay`, `aplay -q`, `afplay` (macOS) in turn. `which` turns the name into the executable's path.
pub fn player_argv(wav: &Path, which: impl Fn(&str) -> Option<PathBuf>) -> Option<Vec<OsString>> {
    for (name, extra) in [("pw-play", None), ("paplay", None), ("aplay", Some("-q")), ("afplay", None)] {
        if let Some(exe) = which(name) {
            let mut argv = vec![exe.into_os_string()];
            argv.extend(extra.map(OsString::from));
            argv.push(wav.as_os_str().to_owned());
            return Some(argv);
        }
    }
    None
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join(name)).find(|p| p.is_file())
}

fn cache_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let local = std::env::var_os("LOCALAPPDATA").filter(|d| !d.is_empty())?;
        return Some(PathBuf::from(local).join("pinshuo").join("sounds"));
    }
    #[cfg(not(windows))]
    cache_dir_xdg()
}

#[cfg(not(windows))]
fn cache_dir_xdg() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CACHE_HOME") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var_os("HOME")?).join(".cache"),
    };
    Some(base.join("pinshuo").join("sounds"))
}

/// The WAV file in the cache: synthesized and written if missing (a temp file first, then renamed). The file name carries the timbre, recipe checksum and volume.
fn wav_file(dir: &Path, kind: Kind, style: &str, volume: f64) -> std::io::Result<PathBuf> {
    let style = if recipe(style, kind).is_some() { style } else { DEFAULT_STYLE };
    cached_wav(dir, kind.name(), style, recipe(style, kind).unwrap_or(&[]), volume)
}

fn cached_wav(dir: &Path, name: &str, style: &str, parts: &[Part], volume: f64) -> std::io::Result<PathBuf> {
    let path = dir.join(format!("{name}-{style}-{}-v{}.wav", recipe_tag(parts), (volume * 100.0).round() as u32));
    if !path.exists() {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, wav_bytes(&scaled(parts, volume)))?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(path)
}

fn spawn_player(argv: &[OsString]) -> Option<std::process::Child> {
    std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()
}

type Which = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

/// Plays the prompt sound. `play` never blocks and never fails: no player, an unwritable cache dir, or a failing player all mean silence.
pub struct Player {
    /// Value of the environment variable `PINSHUO_VOICE_SOUND`; if unset, the two switch files in the config directory are checked (reread before each playback, so a change takes effect at once).
    setting: Option<String>,
    config: Option<PathBuf>,
    cache: Option<PathBuf>,
    which: Which,
    /// When the last fork tick was played.
    ticked: Mutex<Option<std::time::Instant>>,
}

impl Player {
    pub fn from_env() -> Player {
        Player { setting: std::env::var("PINSHUO_VOICE_SOUND").ok(), config: crate::settings::config_dir(), cache: cache_dir(), which: Arc::new(find_in_path), ticked: Mutex::new(None) }
    }

    #[cfg(test)]
    pub fn with(setting: Option<&str>, cache: PathBuf, which: impl Fn(&str) -> Option<PathBuf> + Send + Sync + 'static) -> Player {
        Player { setting: setting.map(str::to_owned), config: None, cache: Some(cache), which: Arc::new(which), ticked: Mutex::new(None) }
    }

    #[cfg(test)]
    pub fn with_config(mut self, config: PathBuf) -> Player {
        self.config = Some(config);
        self
    }

    /// Current timbre and volume (the config files are reread each time).
    fn style_and_volume(&self) -> (String, f64) {
        let names: Vec<&str> = STYLES.iter().map(|(n, ..)| *n).collect();
        let style = crate::settings::choice_word(self.config.as_deref(), "voice-sound-style", &names, DEFAULT_STYLE);
        let level = crate::settings::choice_word(self.config.as_deref(), "voice-sound-volume", &VOLUMES.map(|(n, _)| n), DEFAULT_VOLUME);
        (style, volume_level(&level).unwrap_or(VOLUME))
    }

    pub fn play(&self, kind: Kind) {
        let setting = crate::settings::sound_setting(self.setting.as_deref(), self.config.as_deref());
        if !enabled(kind, setting.as_deref()) {
            return;
        }
        let (style, volume) = self.style_and_volume();
        let Some(dir) = self.cache.clone() else { return };
        let Ok(wav) = wav_file(&dir, kind, &style, volume) else { return };
        self.start(&wav);
    }

    /// The fork tick, unless it is off or the last one was just now.
    pub fn tick(&self) {
        if matches!(self.setting.as_deref().map(str::trim), Some("off" | "start" | "done")) {
            return;
        }
        let names: Vec<&str> = fork_styles().map(|(n, _)| n).collect();
        let style = crate::settings::choice_word(self.config.as_deref(), "voice-sound-fork", &names, DEFAULT_FORK_STYLE);
        let Some(parts) = fork_recipe(&style) else { return };
        {
            let mut last = self.ticked.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_some_and(|at| at.elapsed() < FORK_MIN_GAP) {
                return;
            }
            *last = Some(std::time::Instant::now());
        }
        let (_, volume) = self.style_and_volume();
        let Some(dir) = self.cache.clone() else { return };
        let Ok(wav) = cached_wav(&dir, "fork", &style, parts, volume * FORK_GAIN) else { return };
        self.start(&wav);
    }

    fn start(&self, wav: &Path) {
        let Some(argv) = player_argv(wav, &*self.which) else { return };
        if let Some(mut child) = spawn_player(&argv) {
            // Do not wait for it: a separate thread reaps it, so no zombie process is left behind.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }

    /// Player for previews: shares the cache and the player lookup, and ignores the switches.
    pub fn preview(&self) -> Preview {
        Preview { cache: self.cache.clone(), which: self.which.clone(), generation: Arc::new(Mutex::new(0)) }
    }
}

/// Preview: plays the start tone at the given timbre and volume level, pauses briefly, then plays the done tone. A new preview interrupts the old one (the old one no longer plays its second tone).
#[derive(Clone)]
pub struct Preview {
    cache: Option<PathBuf>,
    which: Which,
    generation: Arc<Mutex<u64>>,
}

impl Preview {
    /// One fork tick in the given timbre and volume level; silent for `off`.
    pub fn tick(&self, style: &str, volume: &str) {
        let (Some(dir), Some(parts)) = (self.cache.clone(), fork_recipe(style)) else { return };
        let Ok(wav) = cached_wav(&dir, "fork", style, parts, volume_level(volume).unwrap_or(VOLUME) * FORK_GAIN) else { return };
        let Some(argv) = player_argv(&wav, &*self.which) else { return };
        if let Some(mut child) = spawn_player(&argv) {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }

    /// Runs the preview on another thread and returns at once. `style` and `volume` fall back to the defaults if unrecognized.
    pub fn play(&self, style: &str, volume: &str) {
        let Some(dir) = self.cache.clone() else { return };
        let level = volume_level(volume).unwrap_or(VOLUME);
        let me = {
            let mut g = self.generation.lock().unwrap_or_else(|e| e.into_inner());
            *g += 1;
            *g
        };
        let (which, generation, style) = (self.which.clone(), self.generation.clone(), style.to_owned());
        std::thread::spawn(move || {
            let current = || *generation.lock().unwrap_or_else(|e| e.into_inner()) == me;
            for (i, kind) in [Kind::Start, Kind::Done].into_iter().enumerate() {
                if i > 0 {
                    std::thread::sleep(PREVIEW_GAP);
                }
                if !current() {
                    return;
                }
                let Ok(wav) = wav_file(&dir, kind, &style, level) else { return };
                let Some(argv) = player_argv(&wav, &*which) else { return };
                if let Some(mut child) = spawn_player(&argv) {
                    // Wait for it to finish, so the second tone does not sit on top of the first and a new preview can still interrupt between the two.
                    let _ = child.wait();
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_is_short_and_done_is_lower_and_longer() {
        let start = samples(Kind::Start, DEFAULT_STYLE, VOLUME);
        let done = samples(Kind::Done, DEFAULT_STYLE, VOLUME);
        assert!((start.len() as f64 / SAMPLE_RATE as f64) <= START_MAX_SECONDS + 1e-9, "start tone must be at most 200 ms: the microphone is open");
        assert!(done.len() > start.len(), "done tone is longer than the start tone");
        // Peak ≈ 0.30 of full scale.
        for s in [&start, &done] {
            let peak = s.iter().map(|x| x.unsigned_abs() as f64).fold(0.0, f64::max);
            assert!((peak / 32767.0 - VOLUME).abs() < 0.01, "peak {}", peak / 32767.0);
        }
        // The start tone is higher: more zero crossings (per unit time).
        let crossings = |s: &[i16]| s.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count() as f64 / s.len() as f64;
        assert!(crossings(&start) > crossings(&done), "start tone pitch is higher than the done tone");
    }

    #[test]
    fn every_style_has_a_short_start_and_a_done_and_both_are_audible() {
        assert_eq!(styles().count(), 9);
        assert_eq!(styles().next(), Some(("woodblock", "木鱼")), "woodblock is first, and is the default");
        for (name, _) in styles() {
            let start = samples(Kind::Start, name, 0.5);
            let done = samples(Kind::Done, name, 0.5);
            assert!(start.len() as f64 / SAMPLE_RATE as f64 <= START_MAX_SECONDS + 1e-9, "{name}: start tone {} s", start.len() as f64 / SAMPLE_RATE as f64);
            assert!(!done.is_empty(), "{name}");
            for s in [&start, &done] {
                let peak = s.iter().map(|x| x.unsigned_abs() as f64).fold(0.0, f64::max) / 32767.0;
                assert!((peak - 0.5).abs() < 0.01, "{name}: peak {peak}");
            }
        }
    }

    #[test]
    fn styles_sound_different_and_unknown_style_falls_back_to_default() {
        let mut seen = std::collections::HashSet::new();
        for (name, _) in styles() {
            assert!(seen.insert(samples(Kind::Start, name, VOLUME)), "{name}'s start tone matches another timbre");
        }
        assert_eq!(samples(Kind::Done, "no-such-style", VOLUME), samples(Kind::Done, DEFAULT_STYLE, VOLUME));
    }

    #[test]
    fn fork_ticks_are_very_short_and_distinct() {
        let mut seen = std::collections::HashSet::new();
        for (name, _) in fork_styles().filter(|(n, _)| *n != FORK_OFF) {
            let s = scaled(fork_recipe(name).expect("every name but off has a tone"), VOLUME);
            assert!(s.len() as f64 / SAMPLE_RATE as f64 <= 0.06, "{name}");
            assert!(seen.insert(s), "{name} matches another tick");
        }
        assert!(fork_recipe(DEFAULT_FORK_STYLE).is_some() && fork_recipe(FORK_OFF).is_none());
    }

    #[test]
    fn volume_levels_scale_the_peak() {
        assert_eq!(VOLUMES.map(|(n, _)| n), ["low", "medium", "high"]);
        assert_eq!(volume_level("medium"), Some(VOLUME));
        assert_eq!(volume_level("loud"), None);
        for (name, level) in VOLUMES {
            let peak = samples(Kind::Done, "bell", level).iter().map(|x| x.unsigned_abs() as f64).fold(0.0, f64::max) / 32767.0;
            assert!((peak - level).abs() < 0.01, "{name}:{peak}");
        }
    }

    #[test]
    fn synthesis_is_deterministic_and_fades_in_and_out() {
        assert_eq!(samples(Kind::Start, "bubble", VOLUME), samples(Kind::Start, "bubble", VOLUME));
        let s = samples(Kind::Done, DEFAULT_STYLE, VOLUME);
        assert_eq!(s[0], 0);
        assert!(s[s.len() - 1].unsigned_abs() < 200, "ends with a fade-out");
    }

    #[test]
    fn wav_is_a_valid_16_bit_mono_44100_file() {
        let s = samples(Kind::Start, DEFAULT_STYLE, VOLUME);
        let w = wav_bytes(&s);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes([w[22], w[23]]), 1, "mono");
        assert_eq!(u32::from_le_bytes([w[24], w[25], w[26], w[27]]), 44_100);
        assert_eq!(u16::from_le_bytes([w[34], w[35]]), 16);
        assert_eq!(u32::from_le_bytes([w[40], w[41], w[42], w[43]]) as usize, s.len() * 2);
        assert_eq!(w.len(), 44 + s.len() * 2);
    }

    #[test]
    fn switch_values() {
        for (setting, start, done) in [(None, true, true), (Some("on"), true, true), (Some("off"), false, false), (Some("start"), true, false), (Some("done"), false, true), (Some("nonsense"), true, true)] {
            assert_eq!((enabled(Kind::Start, setting), enabled(Kind::Done, setting)), (start, done), "{setting:?}");
        }
    }

    #[test]
    fn cue_fires_once_per_event_and_never_for_failures() {
        assert_eq!(cue(None, Some((1, 0))), Some(Kind::Start), "start recording");
        assert_eq!(cue(Some((1, 0)), Some((1, 0))), None, "a volume update resends the Scene; it must not sound again");
        assert_eq!(cue(Some((1, 0)), Some((2, 0))), None, "entering recognition does not sound");
        assert_eq!(cue(Some((2, 0)), Some((3, 1))), Some(Kind::Done), "final text lands on screen");
        assert_eq!(cue(Some((3, 1)), Some((3, 1))), None, "the same result sounds only once");
        for outcome in [2, 3, 4] {
            assert_eq!(cue(Some((2, 0)), Some((3, outcome))), None, "no input, cancel or failure is silent ({outcome})");
        }
        assert_eq!(cue(Some((3, 1)), None), None, "collapsing the panel does not sound");
        assert_eq!(cue(Some((3, 1)), Some((1, 0))), Some(Kind::Start), "the next press sounds again");
    }

    #[test]
    fn player_order_is_pipewire_pulse_alsa() {
        let wav = Path::new("/c/a.wav");
        let all = |n: &str| Some(PathBuf::from(format!("/bin/{n}")));
        assert_eq!(player_argv(wav, all).unwrap()[0], OsString::from("/bin/pw-play"));
        let no_pw = |n: &str| (n != "pw-play").then(|| PathBuf::from(format!("/bin/{n}")));
        assert_eq!(player_argv(wav, no_pw).unwrap()[0], OsString::from("/bin/paplay"));
        let only_alsa = |n: &str| (n == "aplay").then(|| PathBuf::from("/bin/aplay"));
        assert_eq!(player_argv(wav, only_alsa).unwrap(), vec![OsString::from("/bin/aplay"), "-q".into(), "/c/a.wav".into()]);
        assert!(player_argv(wav, |_| None).is_none());
    }

    /// A fake player: appends the arguments it receives to the log file.
    #[cfg(unix)]
    fn fake_player(dir: &Path, body: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("calls.log");
        let exe = dir.join("pw-play");
        std::fs::write(&exe, format!("#!/bin/sh\necho \"$@\" >> '{}'\n{body}\n", log.display())).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        (exe, log)
    }

    #[cfg(unix)]
    fn calls(log: &Path) -> usize {
        std::fs::read_to_string(log).map(|t| t.lines().count()).unwrap_or(0)
    }

    #[cfg(unix)]
    fn wait_for(f: impl Fn() -> bool) -> bool {
        for _ in 0..100 {
            if f() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }

    #[cfg(unix)]
    #[test]
    fn play_runs_the_player_with_the_cached_wav_and_does_not_synthesise_twice() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, log) = fake_player(dir.path(), "");
        let cache = dir.path().join("cache");
        let player = Player::with(None, cache.clone(), move |n| (n == "pw-play").then(|| exe.clone()));
        player.play(Kind::Start);
        assert!(wait_for(|| calls(&log) == 1), "player called once");
        let wav = wav_file(&cache, Kind::Start, DEFAULT_STYLE, VOLUME).unwrap();
        assert!(wav.file_name().unwrap().to_str().unwrap().starts_with("start-woodblock-"), "{wav:?}");
        assert!(wav.file_name().unwrap().to_str().unwrap().ends_with("-v30.wav"));
        assert!(std::fs::read_to_string(&log).unwrap().contains(wav.to_str().unwrap()));
        let before = std::fs::metadata(&wav).unwrap().modified().unwrap();
        player.play(Kind::Start);
        assert!(wait_for(|| calls(&log) == 2));
        assert_eq!(std::fs::metadata(&wav).unwrap().modified().unwrap(), before, "a second call does not re-synthesize");
        player.play(Kind::Done);
        assert!(wait_for(|| calls(&log) == 3 && wav_file(&cache, Kind::Done, DEFAULT_STYLE, VOLUME).unwrap().exists()));
    }

    #[cfg(unix)]
    #[test]
    fn play_reads_style_and_volume_from_the_config_files_each_time() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, log) = fake_player(dir.path(), "");
        let cache = dir.path().join("cache");
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let player = Player::with(None, cache.clone(), move |_| Some(exe.clone())).with_config(config.clone());
        std::fs::write(config.join("voice-sound-style"), "bell\n").unwrap();
        std::fs::write(config.join("voice-sound-volume"), "high\n").unwrap();
        player.play(Kind::Start);
        assert!(wait_for(|| calls(&log) == 1));
        assert!(wav_file(&cache, Kind::Start, "bell", 0.50).unwrap().exists());
        assert!(std::fs::read_to_string(&log).unwrap().contains("start-bell-"));
        // A changed config is used next time; an unrecognized value falls back to the default.
        std::fs::write(config.join("voice-sound-style"), "nonsense\n").unwrap();
        std::fs::write(config.join("voice-sound-volume"), "low\n").unwrap();
        player.play(Kind::Done);
        assert!(wait_for(|| calls(&log) == 2));
        assert!(std::fs::read_to_string(&log).unwrap().contains("done-woodblock-"));
        assert!(std::fs::read_to_string(&log).unwrap().contains("-v15.wav"));
    }

    #[cfg(unix)]
    #[test]
    fn preview_plays_start_then_done_ignores_the_switch_and_a_new_preview_interrupts() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, log) = fake_player(dir.path(), "");
        let e = exe.clone();
        // Previews must work even when the switch is off.
        let player = Player::with(Some("off"), dir.path().join("cache"), move |_| Some(e.clone()));
        let preview = player.preview();
        preview.play("glass", "high");
        assert!(wait_for(|| calls(&log) == 2), "start tone first, then the done tone");
        let text = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].contains("start-glass-") && lines[0].contains("-v50.wav"), "{text}");
        assert!(lines[1].contains("done-glass-"), "{text}");
        // Interrupt: right after the first tone, a new preview arrives; the old second tone must not play.
        let (slow, _) = fake_player(dir.path(), "sleep 0.4"); // same log, swap in a slow player
        let preview2 = Player::with(None, dir.path().join("cache2"), move |_| Some(slow.clone())).preview();
        preview2.play("sine", "low");
        std::thread::sleep(std::time::Duration::from_millis(100));
        preview2.play("drop", "low");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(!text.contains("done-sine-"), "the old preview's second tone was interrupted: {text}");
        assert!(text.contains("done-drop-"), "the new preview played through fully: {text}");
    }

    #[cfg(unix)]
    #[test]
    fn switch_off_and_missing_player_are_silent_and_do_not_fail() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, log) = fake_player(dir.path(), "");
        let e = exe.clone();
        Player::with(Some("off"), dir.path().join("c1"), move |_| Some(e.clone())).play(Kind::Start);
        Player::with(Some("done"), dir.path().join("c2"), move |_| Some(exe.clone())).play(Kind::Start);
        Player::with(None, dir.path().join("c3"), |_| None).play(Kind::Start); // no player
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(calls(&log), 0);
        // The cache dir cannot be written (its parent path is a file): silent, no crash.
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").unwrap();
        Player::with(None, blocker.join("sub"), |_| Some(PathBuf::from("/bin/true"))).play(Kind::Start);
    }

    #[cfg(unix)]
    #[test]
    fn a_slow_player_does_not_block_the_caller() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, _log) = fake_player(dir.path(), "sleep 5");
        let player = Player::with(None, dir.path().join("cache"), move |_| Some(exe.clone()));
        let started = std::time::Instant::now();
        player.play(Kind::Start);
        player.play(Kind::Done);
        assert!(started.elapsed() < std::time::Duration::from_millis(500), "play must not wait for the player: {:?}", started.elapsed());
    }
}
