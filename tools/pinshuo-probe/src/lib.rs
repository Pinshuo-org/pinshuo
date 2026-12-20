//! Pinshuo backend checker (library part).
//!
//! Connects to a backend that implements `pinshuo.engine.v1.EngineService` and checks, against its own declarations, whether the declarations and behavior conform to
//! `protocol/engine/` (the contract and `features.md`). No Gateway or microphone is needed: speech only checks the protocol and state machine,
//! and no audio is fed in. Checks have three levels:
//!
//! - MUST: a violation means the backend fails; the result is a failure.
//! - SHOULD: recommended; a violation only gives a warning (it counts as a failure with `--strict`).
//! - MAY: optional behavior; informational only.
//!
//! By default, recognized text, candidates and pinyin content are not printed; only counts and status are. To see plain text, explicitly enable `show_text` (the protocol's privacy rule).

mod checks;
mod connect;
mod postprocess;
mod reply;

use std::fmt;
use std::time::Duration;

use serde::Serialize;

pub use connect::{connect, Target};

/// Constraint level of a check.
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

/// Result of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pass,
    /// A SHOULD was not met, or a MAY note.
    Warn,
    /// A MUST was not met.
    Fail,
    /// Precondition not met (e.g. backend unavailable); not checked.
    Skip,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub id: &'static str,
    pub requirement: Requirement,
    pub status: Status,
    pub title: &'static str,
    /// Description for humans. Contains no recognized text or input content (unless `show_text` is enabled).
    pub detail: String,
}

/// Which parts to check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Check according to the capabilities the backend declares (default).
    Auto,
    /// Check only declarations and health.
    Declaration,
    /// Declarations, health and pinyin (the backend must declare pinyin).
    Pinyin,
    /// Declarations, health and voice (the backend must declare voice).
    Speech,
    /// Require both pinyin and voice; missing either counts as a failure.
    Full,
    /// A completion container (`pinshuo.postprocess.v1`, the translation container): declarations, health and `Complete`. It speaks another service than the engines, so it is never chosen by `Auto`.
    Postprocess,
}

/// An expectation on a declaration: `key` must exist, and if a `value` is given it must also be equal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expectation {
    pub key: String,
    pub value: Option<String>,
}

impl std::str::FromStr for Expectation {
    type Err = String;

    /// `key` or `key=value`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (key, value) = match s.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (s, None),
        };
        if key.is_empty() {
            return Err("key must not be empty".to_string());
        }
        Ok(Self { key: key.to_string(), value })
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    pub profile: Profile,
    /// Wait limit for each RPC.
    pub timeout: Duration,
    /// Voice: how long to wait after release for final or no_speech.
    pub speech_timeout: Duration,
    /// Voice: how long to hold after pressing and before release. A real engine needs over a hundred milliseconds to open the microphone; holding too briefly records no audio at all.
    pub speech_hold: Duration,
    /// Annotation or label that must be present in the declaration (annotations are checked first, then labels).
    pub require: Vec<Expectation>,
    /// Content check: after typing this pinyin, the candidates should include this text. When the table is empty, the built-in check is used (nihao → 你好).
    pub expect_candidates: Vec<(String, String)>,
    /// Include the plain text of candidates, committed text and recognized text in the output. By default only counts are given.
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

/// All results of one check run.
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

    /// No failures (with `strict`, warnings are not allowed either).
    pub fn passed(&self, strict: bool) -> bool {
        self.count(Status::Fail) == 0 && (!strict || self.count(Status::Warn) == 0)
    }

    pub fn find(&self, id: &str) -> Option<&Check> {
        self.checks.iter().find(|c| c.id == id)
    }

    /// Human-readable text.
    pub fn render_text(&self) -> String {
        let mut out = format!(
            "target {}\nengine {}  version {}  protocol {}\n\n",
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
        serde_json::to_string_pretty(self).expect("report can be serialized")
    }
}

/// Errors other than check failures: cannot connect, or no declaration could be read.
#[derive(Debug)]
pub enum ProbeError {
    Connect(String),
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProbeError::Connect(detail) => write!(f, "cannot connect to backend: {detail}"),
        }
    }
}

impl std::error::Error for ProbeError {}

/// Runs all checks against a connected backend.
pub async fn run(
    channel: tonic::transport::Channel,
    target: &str,
    options: &Options,
) -> Report {
    if options.profile == Profile::Postprocess {
        postprocess::run(channel, target, options).await
    } else {
        checks::run(channel, target, options).await
    }
}
