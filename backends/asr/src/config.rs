//! 后端配置。无效取值直接报错,不静默改用默认值。

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Config {
    /// 引擎标识,写在能力声明里,例如 "sensevoice"、"azure"。
    pub engine_id: String,
    /// 识别服务的 Unix socket(绝对路径)。
    pub socket: PathBuf,
    /// 输入电平读者的命令(程序加参数,标准输出是 s16le 单声道原始音频)。`None` 时能力声明里没有 `feature.pinshuo.dev/speech-level`。
    pub level_command: Option<Vec<OsString>>,
    /// 识别服务接受词表(方法 `vocabulary.set`)。为真时能力声明里有 `feature.pinshuo.dev/vocabulary`。
    pub vocabulary: bool,
    /// 语音优先级(`param.pinshuo.dev/speech-priority`),数字越小越优先。`None` 不声明。同一个程序跑多个引擎,
    /// 每个引擎的排位不同,所以由命令行给(`--speech-priority`),不写死在程序里。
    pub speech_priority: Option<u32>,
    /// 音频由 Gateway 推来(决策 0045,特性 `feature.pinshuo.dev/audio-input`):后端把音频经 `speech.audio` 交给识别服务,
    /// 服务不再自己录麦克风。为真时不能同时设 `level_command`(电平由 Gateway 算)。
    pub audio_input: bool,
    /// 松开之后等 Gateway 的音频送进服务的上限;到了就不等,直接松开。
    pub audio_drain_max: Duration,
    /// 与服务之间一次请求和应答的上限。
    pub io_timeout: Duration,
    /// 一段语音在没有任何后续调用时的最长保留时间。超过后,新的按下可以顶替它(Gateway 异常退出时不会永久占住引擎)。
    pub stale_after: Duration,
}

impl Config {
    pub fn new(engine_id: impl Into<String>, socket: impl Into<PathBuf>) -> Self {
        Self {
            engine_id: engine_id.into(),
            socket: socket.into(),
            level_command: None,
            vocabulary: false,
            speech_priority: None,
            audio_input: false,
            audio_drain_max: Duration::from_secs(3),
            io_timeout: Duration::from_secs(5),
            stale_after: Duration::from_secs(120),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let id = self.engine_id.trim();
        if id.is_empty()
            || id.len() > 32
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!(
                "engine_id 只能是 1 到 32 个字母、数字、-、_,收到: {}",
                self.engine_id
            ));
        }
        if !self.socket.is_absolute() {
            return Err("识别服务的 socket 必须是绝对路径".to_string());
        }
        if self.audio_input && self.level_command.is_some() {
            return Err("音频输入由 Gateway 采集并算电平,不能同时设置 level_command".to_string());
        }
        if self.audio_input && self.audio_drain_max.is_zero() {
            return Err("audio_drain_max 必须大于 0".to_string());
        }
        if self.io_timeout.is_zero() {
            return Err("io_timeout 必须大于 0".to_string());
        }
        if self.stale_after.is_zero() {
            return Err("stale_after 必须大于 0".to_string());
        }
        Ok(())
    }
}
