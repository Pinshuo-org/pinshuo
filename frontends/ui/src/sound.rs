//! 语音提示音:按住说话开始时一声短促的"开始音",最终文字上屏时一声"完成音"。
//!
//! 取自台阶输入法(`taijie-voice-hud`、`scripts/lib/prompt_sounds.py`)的做法和默认值:
//! - 默认音色是木鱼(woodblock):开始音 900 Hz、约 70 毫秒,完成音 620 Hz、约 90 毫秒,比开始音低。
//!   开始音必须短(不超过 200 毫秒):这时麦克风是开着的,太长会被录进去。
//! - 首次使用时合成 WAV 缓存到 `$XDG_CACHE_HOME/pinshuo/sounds`,峰值是满量程的 0.30。
//! - 依次找 `pw-play`、`paplay`、`aplay -q`,子进程不等待(另起线程回收);都没有或失败就保持沉默,界面照常。
//! - 失败、取消、没听到都不出声(什么也没有输入)。
//! - 开关:环境变量 `PINSHUO_VOICE_SOUND`,`off` 全关,`start` 只开始音,`done` 只完成音,其他(含未设置)全开;
//!   没设环境变量时看 `~/.config/pinshuo/voice-sound-start`、`voice-sound-done`(内容为 `off` 就关,见 `settings.rs`)。
//!
//! 为什么放在辅助进程:收到 Scene 的那一刻就是该响的时刻,不必再让前端多一条消息。代价是辅助进程不可用时没有声音
//! (此时语音面板也没有)。这条取舍在 `docs/ui-parity-taijie.md` 的 S8。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub const SAMPLE_RATE: u32 = 44_100;
/// 峰值占满量程的比例(台阶的 medium)。
pub const VOLUME: f64 = 0.30;
/// 开始音的时长上限(秒)。
#[cfg(test)]
pub const START_MAX_SECONDS: f64 = 0.2;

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

    /// 木鱼:(频率 Hz, 秒, 衰减时间常数, 噪声比例, 随机种子)。
    fn recipe(self) -> (f64, f64, f64, f64, u64) {
        match self {
            Kind::Start => (900.0, 0.07, 0.014, 0.35, 1),
            Kind::Done => (620.0, 0.09, 0.018, 0.35, 2),
        }
    }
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

/// 16 位单声道采样,最响的一个等于 `volume` 倍满量程。
pub fn samples(kind: Kind, volume: f64) -> Vec<i16> {
    let (freq, seconds, decay, noise, seed) = kind.recipe();
    let rate = SAMPLE_RATE as f64;
    let n = (rate * seconds) as usize;
    let mut rnd = noise_source(seed);
    let mut raw: Vec<f64> = (0..n)
        .map(|i| {
            let t = i as f64 / rate;
            let burst = rnd() * noise * (-t * 3.0 / decay).exp();
            ((2.0 * std::f64::consts::PI * freq * t).sin() * (1.0 - noise) + burst) * (-t / decay).exp()
        })
        .collect();
    // 两头各 2 毫秒淡入淡出,不爆音(攻击保持尖锐)。
    let fade = ((rate * 0.002) as usize).clamp(1, n / 2);
    for i in 0..fade.min(n) {
        raw[i] *= i as f64 / fade as f64;
        raw[n - 1 - i] *= i as f64 / fade as f64;
    }
    let peak = raw.iter().fold(0.0f64, |m, x| m.max(x.abs()));
    if peak == 0.0 {
        return vec![0; n];
    }
    let scale = 32767.0 * volume / peak;
    raw.iter().map(|x| (x * scale) as i16).collect()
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
    let base = match std::env::var_os("XDG_CACHE_HOME") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var_os("HOME")?).join(".cache"),
    };
    Some(base.join("pinshuo").join("sounds"))
}

/// 缓存里的 WAV 文件,没有就合成并写入(先写临时文件再改名)。
fn wav_file(dir: &Path, kind: Kind) -> std::io::Result<PathBuf> {
    let path = dir.join(format!("{}-woodblock-v{}.wav", kind.name(), (VOLUME * 100.0).round() as u32));
    if !path.exists() {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{}.{}.tmp", kind.name(), std::process::id()));
        std::fs::write(&tmp, wav_bytes(&samples(kind, VOLUME)))?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(path)
}

/// 播放提示音。`play` 从不阻塞、从不报错:没有播放器、缓存目录写不了、播放器失败,都是沉默。
pub struct Player {
    /// 环境变量 `PINSHUO_VOICE_SOUND` 的值;没设时看配置目录里的两个开关文件(每次播放前重读,改了马上生效)。
    setting: Option<String>,
    config: Option<PathBuf>,
    cache: Option<PathBuf>,
    which: Box<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>,
}

impl Player {
    pub fn from_env() -> Player {
        Player { setting: std::env::var("PINSHUO_VOICE_SOUND").ok(), config: crate::settings::config_dir(), cache: cache_dir(), which: Box::new(find_in_path) }
    }

    #[cfg(test)]
    pub fn with(setting: Option<&str>, cache: PathBuf, which: impl Fn(&str) -> Option<PathBuf> + Send + Sync + 'static) -> Player {
        Player { setting: setting.map(str::to_owned), config: None, cache: Some(cache), which: Box::new(which) }
    }

    pub fn play(&self, kind: Kind) {
        let setting = crate::settings::sound_setting(self.setting.as_deref(), self.config.as_deref());
        if !enabled(kind, setting.as_deref()) {
            return;
        }
        let Some(dir) = self.cache.clone() else { return };
        let Ok(wav) = wav_file(&dir, kind) else { return };
        let Some(argv) = player_argv(&wav, &self.which) else { return };
        let spawned = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if let Ok(mut child) = spawned {
            // 不等它:另起一个线程回收,免得留下僵尸进程。
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_is_short_and_done_is_lower_and_longer() {
        let start = samples(Kind::Start, VOLUME);
        let done = samples(Kind::Done, VOLUME);
        assert!((start.len() as f64 / SAMPLE_RATE as f64) <= START_MAX_SECONDS, "开始音必须 ≤ 200 毫秒:麦克风开着");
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
    fn synthesis_is_deterministic_and_fades_in_and_out() {
        assert_eq!(samples(Kind::Start, VOLUME), samples(Kind::Start, VOLUME));
        let s = samples(Kind::Done, VOLUME);
        assert_eq!(s[0], 0);
        assert!(s[s.len() - 1].unsigned_abs() < 200, "结尾淡出");
    }

    #[test]
    fn wav_is_a_valid_16_bit_mono_44100_file() {
        let s = samples(Kind::Start, VOLUME);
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
    fn fake_player(dir: &Path, body: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("calls.log");
        let exe = dir.join("pw-play");
        std::fs::write(&exe, format!("#!/bin/sh\necho \"$@\" >> '{}'\n{body}\n", log.display())).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        (exe, log)
    }

    fn calls(log: &Path) -> usize {
        std::fs::read_to_string(log).map(|t| t.lines().count()).unwrap_or(0)
    }

    fn wait_for(f: impl Fn() -> bool) -> bool {
        for _ in 0..100 {
            if f() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn play_runs_the_player_with_the_cached_wav_and_does_not_synthesise_twice() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, log) = fake_player(dir.path(), "");
        let cache = dir.path().join("cache");
        let player = Player::with(None, cache.clone(), move |n| (n == "pw-play").then(|| exe.clone()));
        player.play(Kind::Start);
        assert!(wait_for(|| calls(&log) == 1), "播放器被调用一次");
        let wav = cache.join("start-woodblock-v30.wav");
        assert!(std::fs::read_to_string(&log).unwrap().contains(wav.to_str().unwrap()));
        let before = std::fs::metadata(&wav).unwrap().modified().unwrap();
        player.play(Kind::Start);
        assert!(wait_for(|| calls(&log) == 2));
        assert_eq!(std::fs::metadata(&wav).unwrap().modified().unwrap(), before, "第二次不重新合成");
        player.play(Kind::Done);
        assert!(wait_for(|| calls(&log) == 3 && cache.join("done-woodblock-v30.wav").exists()));
    }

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
