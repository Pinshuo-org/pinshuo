//! 语音提示音:按住说话开始时一声短促的"开始音",最终文字上屏时一声"完成音"。
//!
//! 取自台阶输入法(`taijie-voice-hud`、`scripts/lib/prompt_sounds.py`)的做法和默认值:
//! - 九种音色(木鱼 woodblock 是默认,另有 sine、drop、bell、bubble、marimba、tick、glass、soft-fifth),每种有开始音和完成音:
//!   开始音偏高或上行,完成音偏低或下行。开始音必须短(不超过 200 毫秒):这时麦克风是开着的,太长会被录进去。
//! - 三档音量(low 0.15、medium 0.30、high 0.50,峰值占满量程的比例)。
//! - 首次使用时合成 WAV 缓存到 `$XDG_CACHE_HOME/pinshuo/sounds`(文件名带音色、配方的校验和和音量),
//!   同一个音色、音量不重复合成。
//! - 依次找 `pw-play`、`paplay`、`aplay -q`,子进程不等待(另起线程回收);都没有或失败就保持沉默,界面照常。
//! - 失败、取消、没听到都不出声(什么也没有输入)。
//! - 开关:环境变量 `PINSHUO_VOICE_SOUND`,`off` 全关,`start` 只开始音,`done` 只完成音,其他(含未设置)全开;
//!   没设环境变量时看 `~/.config/pinshuo/voice-sound-start`、`voice-sound-done`(内容为 `off` 就关,见 `settings.rs`)。
//!   音色和音量来自 `voice-sound-style`、`voice-sound-volume`(设置面板写),每次播放前重读,改了马上生效。
//! - 试听(设置面板里点音色或音量):`Preview` 按所选音量先放开始音、停一会儿再放完成音,不看开关,新的试听打断旧的。
//!
//! 为什么放在辅助进程:收到 Scene 的那一刻就是该响的时刻,不必再让前端多一条消息。代价是辅助进程不可用时没有声音
//! (此时语音面板也没有)。这条取舍在 `docs/ui-parity-taijie.md` 的 S8。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const SAMPLE_RATE: u32 = 44_100;
/// 默认音量(台阶的 medium):峰值占满量程的比例。
pub const VOLUME: f64 = 0.30;
/// 默认音色。
pub const DEFAULT_STYLE: &str = "woodblock";
/// 默认音量档。
pub const DEFAULT_VOLUME: &str = "medium";
/// 音量档名和对应的峰值比例。
pub const VOLUMES: [(&str, f64); 3] = [("low", 0.15), ("medium", 0.30), ("high", 0.50)];
/// 开始音的时长上限(秒)。
#[cfg(test)]
pub const START_MAX_SECONDS: f64 = 0.2;
/// 试听里两个声音之间的静默。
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

/// 泛音:(基频的倍数, 电平)。
type Partials = &'static [(f64, f64)];
const SINE: Partials = &[(1.0, 1.0)];
const SOFT: Partials = &[(1.0, 1.0), (2.0, 0.12)];
const BELL: Partials = &[(1.0, 1.0), (2.76, 0.45), (5.4, 0.2)];
const MARIMBA: Partials = &[(1.0, 1.0), (4.0, 0.35), (10.0, 0.08)];
const GLASS: Partials = &[(1.0, 1.0), (2.4, 0.3)];
const FIFTH: Partials = &[(1.0, 1.0), (3.0, 0.11), (5.0, 0.04)];

/// 一个声音由几段依次播放的部分组成,整体缩放到最响的采样等于音量。
#[derive(Debug, Clone, Copy)]
enum Part {
    /// 音调:频率 Hz、秒、衰减时间常数(0 表示不衰减)、泛音、音高滑动(起点 Hz、终点 Hz,滑动时忽略频率)。
    Tone { freq: f64, secs: f64, decay: f64, partials: Partials, sweep: Option<(f64, f64)> },
    /// 敲击:阻尼正弦加一阵噪声(种子固定,每次听起来一样)。
    Click { freq: f64, secs: f64, decay: f64, noise: f64, seed: u64 },
    /// 静默。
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

/// 音色名、显示名、开始音、完成音。顺序就是设置面板里的顺序。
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

/// 全部音色:(名字, 显示名)。
pub fn styles() -> impl Iterator<Item = (&'static str, &'static str)> {
    STYLES.iter().map(|(name, label, _, _)| (*name, *label))
}

/// 音量档名对应的峰值比例;认不出是 None。
pub fn volume_level(name: &str) -> Option<f64> {
    VOLUMES.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

fn recipe(style: &str, kind: Kind) -> Option<&'static [Part]> {
    STYLES.iter().find(|(name, ..)| *name == style).map(|(_, _, start, done)| if kind == Kind::Start { *start } else { *done })
}

/// 一个确定的伪随机数(同样的种子每次听起来一样)。
fn noise_source(seed: u64) -> impl FnMut() -> f64 {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

/// 一部分的未缩放采样(约 -1 到 1),两头淡入淡出:音调 6 毫秒,敲击 2 毫秒(保持尖锐的攻击),不爆音。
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

/// 16 位单声道采样,最响的一个等于 `volume` 倍满量程。`style` 认不出时回到默认音色。
pub fn samples(kind: Kind, style: &str, volume: f64) -> Vec<i16> {
    let parts = recipe(style, kind).or_else(|| recipe(DEFAULT_STYLE, kind)).expect("默认音色存在");
    let raw: Vec<f64> = parts.iter().flat_map(part_samples).collect();
    let peak = raw.iter().fold(0.0f64, |m, x| m.max(x.abs()));
    if peak == 0.0 {
        return vec![0; raw.len()];
    }
    let scale = 32767.0 * volume / peak;
    raw.iter().map(|x| (x * scale) as i16).collect()
}

/// 配方的校验和(FNV-1a):配方变了文件名就变,缓存里的旧文件不会被误用。
fn recipe_tag(kind: Kind, style: &str) -> String {
    let parts = recipe(style, kind).unwrap_or(&[]);
    let mut hash: u32 = 0x811c_9dc5;
    for b in format!("{parts:?}").bytes() {
        hash = (hash ^ b as u32).wrapping_mul(0x0100_0193);
    }
    format!("{hash:08x}")
}

/// 16 位单声道 WAV 文件的字节。
pub fn wav_bytes(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // 单声道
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

/// `PINSHUO_VOICE_SOUND` 的值是否允许这一种声音。
pub fn enabled(kind: Kind, setting: Option<&str>) -> bool {
    match setting.map(str::trim) {
        Some("off") => false,
        Some("start") => kind == Kind::Start,
        Some("done") => kind == Kind::Done,
        _ => true,
    }
}

/// 语音面板从上一个状态变到这一个状态时,该不该响,响哪一声。状态是 (phase, outcome),没有语音面板为 None。
/// phase:1 录音中,2 识别中,3 结束;outcome:1 有最终文字,其余没有输入。
pub fn cue(previous: Option<(i32, i32)>, next: Option<(i32, i32)>) -> Option<Kind> {
    let (phase, outcome) = next?;
    let was_phase = previous.map(|p| p.0);
    match phase {
        1 if was_phase != Some(1) => Some(Kind::Start),
        3 if outcome == 1 && !(was_phase == Some(3) && previous.map(|p| p.1) == Some(1)) => Some(Kind::Done),
        _ => None,
    }
}

/// 找播放器:依次 `pw-play`、`paplay`、`aplay -q`。`which` 把名字换成可执行文件的路径。
pub fn player_argv(wav: &Path, which: impl Fn(&str) -> Option<PathBuf>) -> Option<Vec<OsString>> {
    for (name, extra) in [("pw-play", None), ("paplay", None), ("aplay", Some("-q"))] {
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

/// 缓存里的 WAV 文件,没有就合成并写入(先写临时文件再改名)。文件名带音色、配方校验和和音量。
fn wav_file(dir: &Path, kind: Kind, style: &str, volume: f64) -> std::io::Result<PathBuf> {
    let style = if recipe(style, kind).is_some() { style } else { DEFAULT_STYLE };
    let path = dir.join(format!("{}-{}-{}-v{}.wav", kind.name(), style, recipe_tag(kind, style), (volume * 100.0).round() as u32));
    if !path.exists() {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{}.{}.tmp", kind.name(), std::process::id()));
        std::fs::write(&tmp, wav_bytes(&samples(kind, style, volume)))?;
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

/// 播放提示音。`play` 从不阻塞、从不报错:没有播放器、缓存目录写不了、播放器失败,都是沉默。
pub struct Player {
    /// 环境变量 `PINSHUO_VOICE_SOUND` 的值;没设时看配置目录里的两个开关文件(每次播放前重读,改了马上生效)。
    setting: Option<String>,
    config: Option<PathBuf>,
    cache: Option<PathBuf>,
    which: Which,
}

impl Player {
    pub fn from_env() -> Player {
        Player { setting: std::env::var("PINSHUO_VOICE_SOUND").ok(), config: crate::settings::config_dir(), cache: cache_dir(), which: Arc::new(find_in_path) }
    }

    #[cfg(test)]
    pub fn with(setting: Option<&str>, cache: PathBuf, which: impl Fn(&str) -> Option<PathBuf> + Send + Sync + 'static) -> Player {
        Player { setting: setting.map(str::to_owned), config: None, cache: Some(cache), which: Arc::new(which) }
    }

    #[cfg(test)]
    pub fn with_config(mut self, config: PathBuf) -> Player {
        self.config = Some(config);
        self
    }

    /// 当前的音色和音量(每次重读配置文件)。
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
        let Some(argv) = player_argv(&wav, &*self.which) else { return };
        if let Some(mut child) = spawn_player(&argv) {
            // 不等它:另起一个线程回收,免得留下僵尸进程。
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }

    /// 试听用的播放器:共用缓存和播放器查找,不看开关。
    pub fn preview(&self) -> Preview {
        Preview { cache: self.cache.clone(), which: self.which.clone(), generation: Arc::new(Mutex::new(0)) }
    }
}

/// 试听:按给定的音色和音量档先放开始音、停一会儿再放完成音。新的试听打断旧的(旧的不再放第二声)。
#[derive(Clone)]
pub struct Preview {
    cache: Option<PathBuf>,
    which: Which,
    generation: Arc<Mutex<u64>>,
}

impl Preview {
    /// 在另一个线程里试听,立刻返回。`style`、`volume` 认不出时用默认值。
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
                    // 等它放完:这样第二声不会压在第一声上,新的试听也能在两声之间打断。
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
        assert!((start.len() as f64 / SAMPLE_RATE as f64) <= START_MAX_SECONDS + 1e-9, "开始音必须 ≤ 200 毫秒:麦克风开着");
        assert!(done.len() > start.len(), "完成音比开始音长");
        // 峰值 ≈ 0.30 满量程。
        for s in [&start, &done] {
            let peak = s.iter().map(|x| x.unsigned_abs() as f64).fold(0.0, f64::max);
            assert!((peak / 32767.0 - VOLUME).abs() < 0.01, "峰值 {}", peak / 32767.0);
        }
        // 开始音更高:过零次数更多(单位时间)。
        let crossings = |s: &[i16]| s.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count() as f64 / s.len() as f64;
        assert!(crossings(&start) > crossings(&done), "开始音音高比完成音高");
    }

    #[test]
    fn every_style_has_a_short_start_and_a_done_and_both_are_audible() {
        assert_eq!(styles().count(), 9);
        assert_eq!(styles().next(), Some(("woodblock", "木鱼")), "木鱼排第一,也是默认");
        for (name, _) in styles() {
            let start = samples(Kind::Start, name, 0.5);
            let done = samples(Kind::Done, name, 0.5);
            assert!(start.len() as f64 / SAMPLE_RATE as f64 <= START_MAX_SECONDS + 1e-9, "{name}:开始音 {} 秒", start.len() as f64 / SAMPLE_RATE as f64);
            assert!(!done.is_empty(), "{name}");
            for s in [&start, &done] {
                let peak = s.iter().map(|x| x.unsigned_abs() as f64).fold(0.0, f64::max) / 32767.0;
                assert!((peak - 0.5).abs() < 0.01, "{name}:峰值 {peak}");
            }
        }
    }

    #[test]
    fn styles_sound_different_and_unknown_style_falls_back_to_default() {
        let mut seen = std::collections::HashSet::new();
        for (name, _) in styles() {
            assert!(seen.insert(samples(Kind::Start, name, VOLUME)), "{name} 的开始音和别的音色相同");
        }
        assert_eq!(samples(Kind::Done, "no-such-style", VOLUME), samples(Kind::Done, DEFAULT_STYLE, VOLUME));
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
        assert!(s[s.len() - 1].unsigned_abs() < 200, "结尾淡出");
    }

    #[test]
    fn wav_is_a_valid_16_bit_mono_44100_file() {
        let s = samples(Kind::Start, DEFAULT_STYLE, VOLUME);
        let w = wav_bytes(&s);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes([w[22], w[23]]), 1, "单声道");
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
        assert_eq!(cue(None, Some((1, 0))), Some(Kind::Start), "开始录音");
        assert_eq!(cue(Some((1, 0)), Some((1, 0))), None, "音量更新重发 Scene,不能再响");
        assert_eq!(cue(Some((1, 0)), Some((2, 0))), None, "进入识别不响");
        assert_eq!(cue(Some((2, 0)), Some((3, 1))), Some(Kind::Done), "最终文字上屏");
        assert_eq!(cue(Some((3, 1)), Some((3, 1))), None, "同一个结果只响一次");
        for outcome in [2, 3, 4] {
            assert_eq!(cue(Some((2, 0)), Some((3, outcome))), None, "没听到、取消、失败都不出声({outcome})");
        }
        assert_eq!(cue(Some((3, 1)), None), None, "面板收起不响");
        assert_eq!(cue(Some((3, 1)), Some((1, 0))), Some(Kind::Start), "下一次按住又响");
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

    /// 一个假播放器:把收到的参数追加进日志文件。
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
        assert!(wait_for(|| calls(&log) == 1), "播放器被调用一次");
        let wav = wav_file(&cache, Kind::Start, DEFAULT_STYLE, VOLUME).unwrap();
        assert!(wav.file_name().unwrap().to_str().unwrap().starts_with("start-woodblock-"), "{wav:?}");
        assert!(wav.file_name().unwrap().to_str().unwrap().ends_with("-v30.wav"));
        assert!(std::fs::read_to_string(&log).unwrap().contains(wav.to_str().unwrap()));
        let before = std::fs::metadata(&wav).unwrap().modified().unwrap();
        player.play(Kind::Start);
        assert!(wait_for(|| calls(&log) == 2));
        assert_eq!(std::fs::metadata(&wav).unwrap().modified().unwrap(), before, "第二次不重新合成");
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
        // 改了配置下一次就用新的;写了不认识的值回到默认。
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
        // 开关是 off 也要能试听。
        let player = Player::with(Some("off"), dir.path().join("cache"), move |_| Some(e.clone()));
        let preview = player.preview();
        preview.play("glass", "high");
        assert!(wait_for(|| calls(&log) == 2), "先开始音再完成音");
        let text = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].contains("start-glass-") && lines[0].contains("-v50.wav"), "{text}");
        assert!(lines[1].contains("done-glass-"), "{text}");
        // 打断:第一声放完后马上又来一个新的试听,旧的第二声不再放。
        let (slow, _) = fake_player(dir.path(), "sleep 0.4"); // 同一个日志,换成慢播放器
        let preview2 = Player::with(None, dir.path().join("cache2"), move |_| Some(slow.clone())).preview();
        preview2.play("sine", "low");
        std::thread::sleep(std::time::Duration::from_millis(100));
        preview2.play("drop", "low");
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(!text.contains("done-sine-"), "旧试听的第二声被打断:{text}");
        assert!(text.contains("done-drop-"), "新的试听完整放完:{text}");
    }

    #[cfg(unix)]
    #[test]
    fn switch_off_and_missing_player_are_silent_and_do_not_fail() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, log) = fake_player(dir.path(), "");
        let e = exe.clone();
        Player::with(Some("off"), dir.path().join("c1"), move |_| Some(e.clone())).play(Kind::Start);
        Player::with(Some("done"), dir.path().join("c2"), move |_| Some(exe.clone())).play(Kind::Start);
        Player::with(None, dir.path().join("c3"), |_| None).play(Kind::Start); // 没有播放器
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(calls(&log), 0);
        // 缓存目录写不了(它的父路径是个文件):静音,不崩。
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
        assert!(started.elapsed() < std::time::Duration::from_millis(500), "play 不能等播放器:{:?}", started.elapsed());
    }
}
