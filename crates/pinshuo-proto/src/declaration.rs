//! 引擎声明(`GetCapabilitiesResponse`)的读、写和检查。手写,不是生成代码。
//!
//! 声明的格式照搬 Kubernetes 的标签和注解,规范见 `protocol/engine/features.md`。
//! 后端用 [`GetCapabilitiesResponse::new`] 加 `with_*` 写声明;Gateway 用 `feature_enabled` 读;
//! 校验程序 `pinshuo-probe` 用 [`GetCapabilitiesResponse::validate`] 检查。

use crate::engine::{GetCapabilitiesResponse, ProtocolVersion};
use crate::{ENGINE_PROTOCOL_MAJOR, ENGINE_PROTOCOL_MINOR};

/// 特性的键(都在注解里)。值是修订号,写成十进制正整数。
pub mod feature {
    /// 拼音输入。
    pub const PINYIN: &str = "feature.pinshuo.dev/pinyin";
    /// 语音输入(按住说话)。
    pub const SPEECH: &str = "feature.pinshuo.dev/speech";
    /// 拼音与语音共用一个引擎,同一时间只允许一个会话占用。要求同时声明拼音和语音。
    pub const EXCLUSIVE: &str = "feature.pinshuo.dev/exclusive";
    /// 录音中报告输入电平(SpeechLevel)。要求声明语音。
    pub const SPEECH_LEVEL: &str = "feature.pinshuo.dev/speech-level";
    /// 接收 Gateway 统一采集、经 `SpeechAudio` 推来的音频,不再自己读麦克风(决策 0045)。要求声明语音。
    pub const AUDIO_INPUT: &str = "feature.pinshuo.dev/audio-input";
    /// 接受词表(SetVocabulary)。要求声明语音。
    pub const VOCABULARY: &str = "feature.pinshuo.dev/vocabulary";
    /// 接受读深(PinyinCandidates,决策 0018)。要求声明拼音。
    pub const CANDIDATE_DEPTH: &str = "feature.pinshuo.dev/candidate-depth";
    /// 批量按键(`PinyinKeyRequest.more_keys`,决策 0033)。要求声明拼音。
    pub const KEY_BATCH: &str = "feature.pinshuo.dev/key-batch";
    /// 拼音后端自己会从用户的选词里学习(自带个人词库),所以 Gateway 的个人词库不再给它的候选加分(决策 0037)。
    /// 要求声明拼音。
    pub const SELF_LEARNING: &str = "feature.pinshuo.dev/self-learning";
    /// 在健康检查里报告自己的资源占用(`GetHealthResponse.resources`,决策 0026)。
    pub const RESOURCE_USAGE: &str = "feature.pinshuo.dev/resource-usage";

    /// 项目登记的全部特性,和各自当前的修订号。登记在 `protocol/engine/features.md`。
    pub const KNOWN: &[(&str, u32)] = &[
        (PINYIN, 1),
        (SPEECH, 1),
        (EXCLUSIVE, 1),
        (SPEECH_LEVEL, 1),
        (VOCABULARY, 1),
        (CANDIDATE_DEPTH, 1),
        (RESOURCE_USAGE, 1),
        (KEY_BATCH, 1),
        (SELF_LEARNING, 1),
        (AUDIO_INPUT, 1),
    ];

    /// 一个已登记特性当前的修订号。
    pub fn revision_of(key: &str) -> Option<u32> {
        KNOWN.iter().find(|(k, _)| *k == key).map(|(_, r)| *r)
    }
}

/// 参数的键(都在注解里)。参数属于某个特性,值的写法由特性规定,登记在 `protocol/engine/features.md`。
pub mod param {
    /// 拼音特性的优先级:非负整数,越小越优先。Gateway 自动登记后端时用它排 `pinyin_engines`(决策 0029)。
    pub const PINYIN_PRIORITY: &str = "param.pinshuo.dev/pinyin-priority";
    /// 语音特性的优先级,写法同拼音。
    pub const SPEECH_PRIORITY: &str = "param.pinshuo.dev/speech-priority";

    /// 项目登记的全部参数。
    pub const KNOWN: &[&str] = &[PINYIN_PRIORITY, SPEECH_PRIORITY];

    /// 没有声明优先级时按这个值排。
    pub const DEFAULT_PRIORITY: u32 = 100;
    /// 优先级的上限。
    pub const MAX_PRIORITY: u32 = 10_000;
}

/// 软件信息的键(都在注解里)。后端报告自己驱动的那个输入法软件的版本,和适配程序自己的 `engine_version` 分开。
/// 值是自由文本,只记录、不参与兼容判断;读的一方不认识或没有就忽略。登记在 `protocol/engine/features.md`。
pub mod software {
    /// 输入法软件的版本,例如 Windows 程序的文件版本、deb 包版本、libime 的发行版包版本。
    pub const VERSION: &str = "software.pinshuo.dev/version";
    /// 输入法所用数据(词库、方案)的版本或指纹,例如 Rime 方案的 `version`、词库文件的 sha256 前缀。
    pub const DATA_VERSION: &str = "software.pinshuo.dev/data-version";
    /// 版本是怎么取得的,便于判断可信度,例如 `pe-version-info`、`dpkg`、`build-time`、`schema-yaml`。
    pub const SOURCE: &str = "software.pinshuo.dev/source";

    /// 项目登记的全部软件信息键。
    pub const KNOWN: &[&str] = &[VERSION, DATA_VERSION, SOURCE];
}

/// 标签的键。
pub mod label {
    /// 后端的种类:`ime`(输入法后端)、`asr`(语音识别适配)、`fake`(测试用)。
    pub const KIND: &str = "pinshuo.dev/kind";

    /// 已登记的标签。
    pub const KNOWN: &[&str] = &[KIND];
}

/// 后端的两项核心能力。拼音与语音是特性,这里只是读写它们时的便利类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Capability {
    Pinyin,
    Speech,
}

impl Capability {
    pub const ALL: [Capability; 2] = [Capability::Pinyin, Capability::Speech];

    pub fn feature_key(self) -> &'static str {
        match self {
            Capability::Pinyin => feature::PINYIN,
            Capability::Speech => feature::SPEECH,
        }
    }

    /// 这项能力的优先级参数的键。
    pub fn priority_key(self) -> &'static str {
        match self {
            Capability::Pinyin => param::PINYIN_PRIORITY,
            Capability::Speech => param::SPEECH_PRIORITY,
        }
    }
}

/// 保留的域名:`pinshuo.dev` 及其子域名。
pub const RESERVED_DOMAIN: &str = "pinshuo.dev";
/// 值的最大字节数。
pub const MAX_VALUE_BYTES: usize = 256;
/// 键里名字部分的最大字符数。
pub const MAX_NAME_CHARS: usize = 63;
/// 键里前缀部分的最大字符数。
pub const MAX_PREFIX_CHARS: usize = 253;
/// 标签表和注解表的键和值合计的最大字节数。
pub const MAX_TOTAL_BYTES: usize = 16 * 1024;

/// 校验发现的问题的等级。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// 建议改,不影响使用(例如缺少 `engine_version`、未登记的 `pinshuo.dev` 键)。
    Warn,
    /// 违反规范,后端不合格。
    Error,
}

/// 一条校验问题。`key` 是相关的标签或注解键(没有则为空)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub level: Level,
    pub key: Option<String>,
    pub message: String,
}

impl Issue {
    fn error(key: Option<&str>, message: impl Into<String>) -> Self {
        Self {
            level: Level::Error,
            key: key.map(str::to_string),
            message: message.into(),
        }
    }

    fn warn(key: Option<&str>, message: impl Into<String>) -> Self {
        Self {
            level: Level::Warn,
            key: key.map(str::to_string),
            message: message.into(),
        }
    }
}

impl GetCapabilitiesResponse {
    /// 当前协议版本、没有任何特性的声明。
    pub fn new(engine_id: impl Into<String>) -> Self {
        Self {
            protocol: Some(ProtocolVersion {
                major: ENGINE_PROTOCOL_MAJOR,
                minor: ENGINE_PROTOCOL_MINOR,
            }),
            engine_id: engine_id.into(),
            ..Self::default()
        }
    }

    pub fn with_engine_version(mut self, version: impl Into<String>) -> Self {
        self.engine_version = version.into();
        self
    }

    pub fn with_label(mut self, key: &str, value: impl Into<String>) -> Self {
        self.labels.insert(key.to_string(), value.into());
        self
    }

    pub fn with_annotation(mut self, key: &str, value: impl Into<String>) -> Self {
        self.annotations.insert(key.to_string(), value.into());
        self
    }

    /// 写输入法软件的版本。空串不写。
    pub fn with_software_version(self, version: impl Into<String>) -> Self {
        self.with_nonempty_annotation(software::VERSION, version.into())
    }

    /// 写输入法所用数据的版本。空串不写。
    pub fn with_software_data_version(self, version: impl Into<String>) -> Self {
        self.with_nonempty_annotation(software::DATA_VERSION, version.into())
    }

    /// 写版本的来源。空串不写。
    pub fn with_software_source(self, source: impl Into<String>) -> Self {
        self.with_nonempty_annotation(software::SOURCE, source.into())
    }

    fn with_nonempty_annotation(self, key: &str, value: String) -> Self {
        let value = value.trim();
        if value.is_empty() {
            self
        } else {
            // 值有上限,超长的截断到字符边界,不让一个异常的版本串把整份声明判成不合格。
            let mut end = value.len().min(MAX_VALUE_BYTES);
            while !value.is_char_boundary(end) {
                end -= 1;
            }
            self.with_annotation(key, &value[..end])
        }
    }

    /// 输入法软件的版本;没报告是 `None`。
    pub fn software_version(&self) -> Option<&str> {
        self.annotations.get(software::VERSION).map(String::as_str).filter(|v| !v.is_empty())
    }

    /// 输入法所用数据的版本;没报告是 `None`。
    pub fn software_data_version(&self) -> Option<&str> {
        self.annotations.get(software::DATA_VERSION).map(String::as_str).filter(|v| !v.is_empty())
    }

    /// 版本的来源;没报告是 `None`。
    pub fn software_source(&self) -> Option<&str> {
        self.annotations.get(software::SOURCE).map(String::as_str).filter(|v| !v.is_empty())
    }

    /// 声明一项特性,修订号取登记表里的当前值。未登记的键按修订号 1 写。
    pub fn with_feature(self, key: &str) -> Self {
        let revision = feature::revision_of(key).unwrap_or(1);
        self.with_annotation(key, revision.to_string())
    }

    /// 条件为真时才声明。
    pub fn with_feature_if(self, condition: bool, key: &str) -> Self {
        if condition {
            self.with_feature(key)
        } else {
            self
        }
    }

    /// 声明拼音或语音。
    pub fn with_capability(self, capability: Capability) -> Self {
        self.with_feature(capability.feature_key())
    }

    /// 协议的主版本;没有带版本的声明按 0(不兼容)处理。
    pub fn protocol_major(&self) -> u32 {
        self.protocol.as_ref().map_or(0, |p| p.major)
    }

    pub fn protocol_minor(&self) -> u32 {
        self.protocol.as_ref().map_or(0, |p| p.minor)
    }

    /// 注解里这项特性的修订号。没有、不是正整数或为 0 都是 `None`。
    pub fn feature_revision(&self, key: &str) -> Option<u32> {
        let revision: u32 = self.annotations.get(key)?.parse().ok()?;
        (revision > 0).then_some(revision)
    }

    /// 这项特性已声明,且修订号是本实现认识的那一个。Gateway 用它决定要不要用这项特性。
    pub fn feature_enabled(&self, key: &str) -> bool {
        match (self.feature_revision(key), feature::revision_of(key)) {
            (Some(declared), Some(known)) => declared == known,
            _ => false,
        }
    }

    /// 声明这项能力的优先级(越小越优先)。没写、不是 0 到 [`param::MAX_PRIORITY`] 的整数都是 `None`,读的一方按
    /// [`param::DEFAULT_PRIORITY`] 处理。
    pub fn priority(&self, capability: Capability) -> Option<u32> {
        let value: u32 = self.annotations.get(capability.priority_key())?.parse().ok()?;
        (value <= param::MAX_PRIORITY).then_some(value)
    }

    /// 写这项能力的优先级。
    pub fn with_priority(self, capability: Capability, priority: u32) -> Self {
        self.with_annotation(capability.priority_key(), priority.to_string())
    }

    /// 声明的核心能力(拼音、语音),只含修订号认识的。
    pub fn capabilities(&self) -> Vec<Capability> {
        Capability::ALL
            .into_iter()
            .filter(|c| self.feature_enabled(c.feature_key()))
            .collect()
    }

    /// 按规范检查声明。没有问题时返回空表。
    pub fn validate(&self) -> Vec<Issue> {
        let mut issues = Vec::new();

        match &self.protocol {
            None => issues.push(Issue::error(None, "缺少 protocol(协议版本)")),
            Some(p) if p.major == 0 => {
                issues.push(Issue::error(None, "protocol.major 不能为 0"));
            }
            Some(_) => {}
        }
        if self.engine_id.trim().is_empty() {
            issues.push(Issue::error(None, "engine_id 不能为空"));
        }
        if self.engine_version.is_empty() {
            issues.push(Issue::warn(None, "没有填 engine_version"));
        }

        let total: usize = self
            .labels
            .iter()
            .chain(self.annotations.iter())
            .map(|(k, v)| k.len() + v.len())
            .sum();
        if total > MAX_TOTAL_BYTES {
            issues.push(Issue::error(
                None,
                format!("标签和注解合计 {total} 字节,超过上限 {MAX_TOTAL_BYTES}"),
            ));
        }

        for key in self.labels.keys() {
            check_key(key, &mut issues);
            if reserved(key) && !label::KNOWN.contains(&key.as_str()) {
                issues.push(Issue::warn(Some(key), "pinshuo.dev 下没有登记这个标签,可能拼错了"));
            }
        }
        for (key, value) in &self.labels {
            if value.len() > MAX_VALUE_BYTES {
                issues.push(Issue::error(Some(key), format!("值超过 {MAX_VALUE_BYTES} 字节")));
            }
        }
        for (key, value) in &self.annotations {
            check_key(key, &mut issues);
            if value.len() > MAX_VALUE_BYTES {
                issues.push(Issue::error(Some(key), format!("值超过 {MAX_VALUE_BYTES} 字节")));
            }
            if let Some(name) = key.strip_prefix("feature.pinshuo.dev/") {
                let _ = name;
                match feature::revision_of(key) {
                    None => issues.push(Issue::warn(
                        Some(key),
                        "feature.pinshuo.dev 下没有登记这个特性,可能拼错了",
                    )),
                    Some(known) => match value.parse::<u32>() {
                        Ok(0) | Err(_) => issues.push(Issue::error(
                            Some(key),
                            format!("特性的值必须是正整数修订号,收到 {value:?}"),
                        )),
                        Ok(declared) if declared != known => issues.push(Issue::warn(
                            Some(key),
                            format!("声明的修订号 {declared} 不是 Gateway 认识的 {known},会被忽略"),
                        )),
                        Ok(_) => {}
                    },
                }
            } else if key.starts_with("param.pinshuo.dev/") {
                // 参数的键由各特性在 features.md 里登记。登记过的检查值的写法;没登记的只检查键的写法。
                if !param::KNOWN.contains(&key.as_str()) {
                    issues.push(Issue::warn(
                        Some(key),
                        "param.pinshuo.dev 下没有登记这个参数,可能拼错了",
                    ));
                } else if value.parse::<u32>().map_or(true, |v| v > param::MAX_PRIORITY) {
                    issues.push(Issue::warn(
                        Some(key),
                        format!("优先级必须是 0 到 {} 的整数,收到 {value:?},会被忽略", param::MAX_PRIORITY),
                    ));
                }
            } else if key.starts_with("software.pinshuo.dev/") {
                // 软件信息是自由文本,只检查键有没有登记。
                if !software::KNOWN.contains(&key.as_str()) {
                    issues.push(Issue::warn(
                        Some(key),
                        "software.pinshuo.dev 下没有登记这个键,可能拼错了",
                    ));
                }
            } else if reserved(key) {
                issues.push(Issue::warn(
                    Some(key),
                    "pinshuo.dev 的注解应在 feature.、param. 或 software. 子域名下",
                ));
            }
        }

        let has = |key: &str| self.feature_enabled(key);
        if !has(feature::PINYIN) && !has(feature::SPEECH) {
            issues.push(Issue::error(None, "至少要声明拼音或语音其中一项"));
        }
        let requires = [
            (feature::EXCLUSIVE, feature::PINYIN),
            (feature::EXCLUSIVE, feature::SPEECH),
            (feature::SPEECH_LEVEL, feature::SPEECH),
            (feature::AUDIO_INPUT, feature::SPEECH),
            (feature::VOCABULARY, feature::SPEECH),
            (feature::CANDIDATE_DEPTH, feature::PINYIN),
            (feature::KEY_BATCH, feature::PINYIN),
            (feature::SELF_LEARNING, feature::PINYIN),
        ];
        for (feature_key, needed) in requires {
            if has(feature_key) && !has(needed) {
                issues.push(Issue::error(
                    Some(feature_key),
                    format!("声明了它就必须同时声明 {needed}"),
                ));
            }
        }
        issues
    }
}

fn reserved(key: &str) -> bool {
    match key.split_once('/') {
        Some((prefix, _)) => prefix == RESERVED_DOMAIN || prefix.ends_with(".pinshuo.dev"),
        None => false,
    }
}

fn check_key(key: &str, issues: &mut Vec<Issue>) {
    let Some((prefix, name)) = key.split_once('/') else {
        issues.push(Issue::error(Some(key), "键必须带域名前缀(前缀/名字)"));
        return;
    };
    if name.contains('/') {
        issues.push(Issue::error(Some(key), "键里只能有一个 /"));
        return;
    }
    if prefix.is_empty() || prefix.len() > MAX_PREFIX_CHARS || !is_dns_name(prefix) {
        issues.push(Issue::error(Some(key), "前缀必须是小写域名"));
    }
    if name.is_empty()
        || name.len() > MAX_NAME_CHARS
        || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
        || !name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        || !name.ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        issues.push(Issue::error(
            Some(key),
            "名字由小写字母、数字、- 和 . 组成,首尾是字母或数字,最长 63 个字符",
        ));
    }
}

fn is_dns_name(prefix: &str) -> bool {
    prefix.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= MAX_NAME_CHARS
            && label.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn errors(r: &GetCapabilitiesResponse) -> Vec<Issue> {
        r.validate().into_iter().filter(|i| i.level == Level::Error).collect()
    }

    fn good() -> GetCapabilitiesResponse {
        GetCapabilitiesResponse::new("demo")
            .with_engine_version("1.0")
            .with_label(label::KIND, "ime")
            .with_capability(Capability::Pinyin)
    }

    #[test]
    fn a_minimal_declaration_is_valid() {
        assert_eq!(good().validate(), vec![]);
        assert_eq!(good().capabilities(), vec![Capability::Pinyin]);
        assert_eq!(good().protocol_major(), ENGINE_PROTOCOL_MAJOR);
    }

    #[test]
    fn unknown_keys_and_vendor_keys_are_not_errors() {
        let r = good()
            .with_annotation("vendor.example.com/anything", "x")
            .with_label("example.com/team", "a");
        assert_eq!(r.validate(), vec![]);
    }

    #[test]
    fn keys_without_a_prefix_are_errors() {
        let r = good().with_annotation("plain", "1");
        assert_eq!(errors(&r).len(), 1);
    }

    #[test]
    fn bad_key_syntax_is_reported() {
        for key in ["Example.com/x", "example.com/X", "example.com/-x", "a/b/c", "/x", "example.com/"] {
            assert_eq!(errors(&good().with_annotation(key, "1")).len(), 1, "{key}");
        }
    }

    #[test]
    fn feature_values_must_be_positive_integers() {
        for value in ["", "0", "-1", "yes", "1.0"] {
            let r = good().with_annotation(feature::VOCABULARY, value).with_feature(feature::SPEECH);
            assert!(!errors(&r).is_empty(), "{value}");
        }
    }

    #[test]
    fn an_unknown_revision_is_ignored_by_readers() {
        let r = good().with_annotation(feature::CANDIDATE_DEPTH, "2");
        assert!(!r.feature_enabled(feature::CANDIDATE_DEPTH));
        assert_eq!(r.feature_revision(feature::CANDIDATE_DEPTH), Some(2));
        assert_eq!(errors(&r), vec![]);
    }

    #[test]
    fn a_typo_under_the_reserved_domain_is_a_warning() {
        let r = good().with_annotation("feature.pinshuo.dev/vocabluary", "1");
        let issues = r.validate();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].level, Level::Warn);
    }

    #[test]
    fn dependent_features_need_their_capability() {
        let r = good().with_feature(feature::SPEECH_LEVEL);
        assert_eq!(errors(&r).len(), 1);
        let r = good().with_feature(feature::EXCLUSIVE);
        assert_eq!(errors(&r).len(), 1);
        let r = good().with_capability(Capability::Speech).with_feature(feature::EXCLUSIVE);
        assert_eq!(errors(&r), vec![]);
    }

    #[test]
    fn priority_is_read_per_capability_and_bad_values_are_ignored() {
        let r = good().with_capability(Capability::Speech).with_priority(Capability::Pinyin, 5);
        assert_eq!(r.priority(Capability::Pinyin), Some(5));
        assert_eq!(r.priority(Capability::Speech), None);
        assert_eq!(r.validate(), vec![]);
        for value in ["", "-1", "x", "1.5", "10001"] {
            let r = good().with_annotation(param::PINYIN_PRIORITY, value);
            assert_eq!(r.priority(Capability::Pinyin), None, "{value}");
            let issues = r.validate();
            assert_eq!(issues.len(), 1, "{value}");
            assert_eq!(issues[0].level, Level::Warn);
        }
        let r = good().with_priority(Capability::Pinyin, param::MAX_PRIORITY);
        assert_eq!(r.priority(Capability::Pinyin), Some(param::MAX_PRIORITY));
    }

    #[test]
    fn an_unregistered_param_under_the_reserved_domain_is_a_warning() {
        let issues = good().with_annotation("param.pinshuo.dev/pinyin-priorty", "1").validate();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].level, Level::Warn);
    }

    #[test]
    fn a_declaration_needs_a_capability_and_an_id() {
        let r = GetCapabilitiesResponse::new("");
        assert_eq!(errors(&r).len(), 2);
    }

    #[test]
    fn a_declaration_without_protocol_is_incompatible() {
        let r = GetCapabilitiesResponse { engine_id: "x".into(), ..Default::default() };
        assert_eq!(r.protocol_major(), 0);
        assert!(!errors(&r).is_empty());
    }

    #[test]
    fn software_info_is_valid_and_readable() {
        let r = good()
            .with_software_version("14.8.0.0")
            .with_software_data_version("v15.9.3")
            .with_software_source("pe-version-info");
        assert_eq!(r.validate(), vec![]);
        assert_eq!(r.software_version(), Some("14.8.0.0"));
        assert_eq!(r.software_data_version(), Some("v15.9.3"));
        assert_eq!(r.software_source(), Some("pe-version-info"));
        assert_eq!(good().software_version(), None);
    }

    #[test]
    fn empty_software_info_is_not_written() {
        let r = good().with_software_version("  ").with_software_data_version("");
        assert!(r.annotations.get(software::VERSION).is_none());
        assert!(r.annotations.get(software::DATA_VERSION).is_none());
    }

    #[test]
    fn an_overlong_software_version_is_truncated_not_rejected() {
        let r = good().with_software_version("版".repeat(200));
        assert!(r.software_version().unwrap().len() <= MAX_VALUE_BYTES);
        assert_eq!(errors(&r), vec![]);
    }

    #[test]
    fn an_unregistered_software_key_is_a_warning() {
        let r = good().with_annotation("software.pinshuo.dev/versoin", "1");
        assert_eq!(errors(&r), vec![]);
        assert_eq!(r.validate().len(), 1);
    }
}
