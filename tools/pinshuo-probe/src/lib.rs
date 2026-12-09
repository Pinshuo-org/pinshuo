//! 拼说后端校验程序(库部分)。
//!
//! 连上一个实现了 `pinshuo.engine.v1.EngineService` 的后端,按它自己的声明检查声明本身和行为是否符合
//! `protocol/engine/`(契约和 `features.md`)。不需要 Gateway,也不需要麦克风:语音只查协议和状态机,
//! 不喂音频。检查分三级:
//!
//! - MUST:违反就是后端不合格,结果为失败。
//! - SHOULD:建议遵守,违反只给警告(加 `--strict` 才算失败)。
//! - MAY:可选行为,只提示。
//!
//! 默认不输出识别文字、候选和拼音内容,只输出数量和状态;要看明文要显式打开 `show_text`(协议的隐私约定)。

mod checks;
mod connect;
mod reply;

use std::fmt;
use std::time::Duration;

use serde::Serialize;

pub use connect::{connect, Target};

/// 检查的约束等级。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Requirement {
    May,
    Should,
    Must,
}

impl fmt::Display for Requirement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Requirement::May => "MAY",
            Requirement::Should => "SHOULD",
            Requirement::Must => "MUST",
        })
    }
}

/// 一项检查的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pass,
    /// 没满足一项 SHOULD,或一项 MAY 的提示。
    Warn,
    /// 没满足一项 MUST。
    Fail,
    /// 前提不成立(例如后端不可用),没有检查。
    Skip,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub id: &'static str,
    pub requirement: Requirement,
    pub status: Status,
    pub title: &'static str,
    /// 给人看的说明。不含识别文字和输入内容(除非开了 `show_text`)。
    pub detail: String,
}

/// 校验哪些部分。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// 按后端声明的能力检查(缺省)。
    Auto,
    /// 只查声明和健康。
    Declaration,
    /// 声明、健康和拼音(后端必须声明了拼音)。
    Pinyin,
    /// 声明、健康和语音(后端必须声明了语音)。
    Speech,
    /// 拼音和语音都要求,缺哪个都算失败。
    Full,
}

/// 对声明的一条期望:`key` 必须存在,给了 `value` 时还必须相等。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expectation {
    pub key: String,
    pub value: Option<String>,
}

impl std::str::FromStr for Expectation {
    type Err = String;

    /// `键` 或 `键=值`。
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (key, value) = match s.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (s, None),
        };
        if key.is_empty() {
            return Err("键不能为空".to_string());
        }
        Ok(Self { key: key.to_string(), value })
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    pub profile: Profile,
    /// 每个 RPC 的等待上限。
    pub timeout: Duration,
    /// 语音:松开后等待 final 或 no_speech 的上限。
    pub speech_timeout: Duration,
    /// 语音:按下之后到松开之前按住多久。真实引擎连上麦克风要一百多毫秒,按得太短会录不到任何音频。
    pub speech_hold: Duration,
    /// 声明里必须有的注解或标签(先查注解,再查标签)。
    pub require: Vec<Expectation>,
    /// 内容检查:输入这串拼音,候选里应该有这段文字。空表用内置的一项(nihao → 你好)。
    pub expect_candidates: Vec<(String, String)>,
    /// 在输出里带上候选、上屏和识别文字的明文。默认只给数量。
    pub show_text: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            profile: Profile::Auto,
            timeout: Duration::from_secs(3),
            speech_timeout: Duration::from_secs(10),
            speech_hold: Duration::from_millis(400),
            require: Vec::new(),
            expect_candidates: Vec::new(),
            show_text: false,
        }
    }
}

/// 一次校验的全部结果。
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub target: String,
    pub engine_id: String,
    pub engine_version: String,
    pub protocol: String,
    pub checks: Vec<Check>,
}

impl Report {
    pub fn count(&self, status: Status) -> usize {
        self.checks.iter().filter(|c| c.status == status).count()
    }

    /// 没有失败(`strict` 时警告也不允许)。
    pub fn passed(&self, strict: bool) -> bool {
        self.count(Status::Fail) == 0 && (!strict || self.count(Status::Warn) == 0)
    }

    pub fn find(&self, id: &str) -> Option<&Check> {
        self.checks.iter().find(|c| c.id == id)
    }

    /// 人看的文本。
    pub fn render_text(&self) -> String {
        let mut out = format!(
            "目标 {}\n引擎 {}  版本 {}  协议 {}\n\n",
            self.target,
            self.engine_id,
            if self.engine_version.is_empty() { "-" } else { &self.engine_version },
            self.protocol
        );
        for c in &self.checks {
            let tag = match c.status {
                Status::Pass => "通过",
                Status::Warn => "警告",
                Status::Fail => "失败",
                Status::Skip => "跳过",
            };
            out.push_str(&format!("[{tag}] {:<5} {:<6} {}", c.id, c.requirement, c.title));
            if !c.detail.is_empty() {
                out.push_str(&format!(" — {}", c.detail));
            }
            out.push('\n');
        }
        out.push_str(&format!(
            "\n通过 {}  警告 {}  失败 {}  跳过 {}\n",
            self.count(Status::Pass),
            self.count(Status::Warn),
            self.count(Status::Fail),
            self.count(Status::Skip)
        ));
        out
    }

    pub fn render_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("报告可以序列化")
    }
}

/// 校验失败的原因之外的错误:连不上、没有声明可读。
#[derive(Debug)]
pub enum ProbeError {
    Connect(String),
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProbeError::Connect(detail) => write!(f, "无法连接后端:{detail}"),
        }
    }
}

impl std::error::Error for ProbeError {}

/// 对一个已连接的后端跑全部检查。
pub async fn run(
    channel: tonic::transport::Channel,
    target: &str,
    options: &Options,
) -> Report {
    checks::run(channel, target, options).await
}
