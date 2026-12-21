//! Reading, writing and checking the engine declaration (`GetCapabilitiesResponse`). Hand-written, not generated code.
//!
//! The declaration format follows Kubernetes labels and annotations; the spec is in `protocol/engine/features.md`.
//! Backends write declarations with [`GetCapabilitiesResponse::new`] plus `with_*`; the Gateway reads them with `feature_enabled`;
//! the validator program `pinshuo-probe` checks them with [`GetCapabilitiesResponse::validate`].

use crate::engine::{GetCapabilitiesResponse, ProtocolVersion};
use crate::{ENGINE_PROTOCOL_MAJOR, ENGINE_PROTOCOL_MINOR};

/// Feature keys (all in annotations). The value is a revision number, written as a positive decimal integer.
pub mod feature {
    /// Pinyin input.
    pub const PINYIN: &str = "feature.pinshuo.dev/pinyin";
    /// Voice input (push to talk).
    pub const SPEECH: &str = "feature.pinshuo.dev/speech";
    /// Pinyin and voice share one engine; only one session may occupy it at a time. Requires declaring both pinyin and voice.
    pub const EXCLUSIVE: &str = "feature.pinshuo.dev/exclusive";
    /// Reports the input level (SpeechLevel) while recording. Requires declaring voice.
    pub const SPEECH_LEVEL: &str = "feature.pinshuo.dev/speech-level";
    /// Receives audio that the Gateway captures centrally and pushes via `SpeechAudio`, instead of reading the microphone itself (decision 0045). Requires declaring voice.
    pub const AUDIO_INPUT: &str = "feature.pinshuo.dev/audio-input";
    /// Keeps the `utterance_id` of `SpeechPressRequest` for the whole segment and echoes it in every `SpeechPollResult.utterance_id`, so a result that belongs to an earlier recognition can be told apart. Requires declaring voice.
    pub const UTTERANCE_ID: &str = "feature.pinshuo.dev/utterance-id";
    /// Accepts vocabularies (SetVocabulary). Requires declaring voice.
    pub const VOCABULARY: &str = "feature.pinshuo.dev/vocabulary";
    /// Accepts candidate depth (PinyinCandidates, decision 0018). Requires declaring pinyin.
    pub const CANDIDATE_DEPTH: &str = "feature.pinshuo.dev/candidate-depth";
    /// Batch keys (`PinyinKeyRequest.more_keys`, decision 0033). Requires declaring pinyin.
    pub const KEY_BATCH: &str = "feature.pinshuo.dev/key-batch";
    /// The pinyin backend learns from the user's choices itself (it carries its own personal lexicon), so the Gateway's personal lexicon no longer adds to its candidate scores (decision 0037).
    /// Requires declaring pinyin.
    pub const SELF_LEARNING: &str = "feature.pinshuo.dev/self-learning";
    /// Reports its own resource usage in the health check (`GetHealthResponse.resources`, decision 0026).
    pub const RESOURCE_USAGE: &str = "feature.pinshuo.dev/resource-usage";
    /// A postprocess container (`pinshuo.postprocess.v1`, decision 0066) serves the translation instruction of `Complete`. Not an engine feature: no pinyin or voice is needed with it.
    pub const TRANSLATION: &str = "feature.pinshuo.dev/translation";

    /// All features registered by the project, with their current revision numbers. Registered in `protocol/engine/features.md`.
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
        (UTTERANCE_ID, 1),
        (TRANSLATION, 1),
    ];

    /// The current revision number of a registered feature.
    pub fn revision_of(key: &str) -> Option<u32> {
        KNOWN.iter().find(|(k, _)| *k == key).map(|(_, r)| *r)
    }
}

/// Parameter keys (all in annotations). A parameter belongs to a feature; the value format is set by the feature and registered in `protocol/engine/features.md`.
pub mod param {
    /// Priority of the pinyin feature: a non-negative integer, lower is higher priority. The Gateway uses it to order `pinyin_engines` when it auto-registers a backend (decision 0029).
    pub const PINYIN_PRIORITY: &str = "param.pinshuo.dev/pinyin-priority";
    /// Priority of the voice feature; same format as pinyin.
    pub const SPEECH_PRIORITY: &str = "param.pinshuo.dev/speech-priority";

    /// All parameters registered by the project.
    pub const KNOWN: &[&str] = &[PINYIN_PRIORITY, SPEECH_PRIORITY];

    /// Value used for sorting when no priority is declared.
    pub const DEFAULT_PRIORITY: u32 = 100;
    /// Upper bound of priority.
    pub const MAX_PRIORITY: u32 = 10_000;
}

/// Software information keys (all in annotations). The backend reports the version of the IME software it drives, separate from the adapter's own `engine_version`.
/// The value is free text: it is only recorded and not used in compatibility checks; a reader that does not recognize it, or finds it absent, ignores it. Registered in `protocol/engine/features.md`.
pub mod software {
    /// Version of the IME software, e.g. the file version of a Windows program, a deb package version, or the distribution package version of libime.
    pub const VERSION: &str = "software.pinshuo.dev/version";
    /// Version or fingerprint of the data the IME uses (dictionary, schema), e.g. the `version` of a Rime schema, or a sha256 prefix of a dictionary file.
    pub const DATA_VERSION: &str = "software.pinshuo.dev/data-version";
    /// How the version was obtained, to judge trustworthiness, e.g. `pe-version-info`, `dpkg`, `build-time`, `schema-yaml`.
    pub const SOURCE: &str = "software.pinshuo.dev/source";

    /// All software information keys registered by the project.
    pub const KNOWN: &[&str] = &[VERSION, DATA_VERSION, SOURCE];
}

/// Label keys.
pub mod label {
    /// Backend kind: `ime` (IME backend), `asr` (speech recognition adapter), `fake` (for tests), `postprocess` (a completion container, decision 0066).
    pub const KIND: &str = "pinshuo.dev/kind";

    /// Registered labels.
    pub const KNOWN: &[&str] = &[KIND];
}

/// The two core capabilities of a backend. Pinyin and voice are features; these are only convenience types for reading and writing them.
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

    /// Key of the priority parameter for this capability.
    pub fn priority_key(self) -> &'static str {
        match self {
            Capability::Pinyin => param::PINYIN_PRIORITY,
            Capability::Speech => param::SPEECH_PRIORITY,
        }
    }
}

/// Reserved domain: `pinshuo.dev` and its subdomains.
pub const RESERVED_DOMAIN: &str = "pinshuo.dev";
/// Maximum number of bytes in a value.
pub const MAX_VALUE_BYTES: usize = 256;
/// Maximum number of characters in the name part of a key.
pub const MAX_NAME_CHARS: usize = 63;
/// Maximum number of characters in the prefix part of a key.
pub const MAX_PREFIX_CHARS: usize = 253;
/// Maximum total number of bytes for the keys and values of the label and annotation tables combined.
pub const MAX_TOTAL_BYTES: usize = 16 * 1024;

/// Severity level of a validation issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Should be changed, does not affect use (e.g. missing `engine_version`, unregistered `pinshuo.dev` key).
    Warn,
    /// Violates the spec; the backend fails.
    Error,
}

/// One validation issue. `key` is the related label or annotation key (empty if none).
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
    /// Current protocol version, with no feature declarations.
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

    /// Writes the version of the IME software. An empty string is not written.
    pub fn with_software_version(self, version: impl Into<String>) -> Self {
        self.with_nonempty_annotation(software::VERSION, version.into())
    }

    /// Writes the version of the data used by the IME. An empty string is not written.
    pub fn with_software_data_version(self, version: impl Into<String>) -> Self {
        self.with_nonempty_annotation(software::DATA_VERSION, version.into())
    }

    /// Writes the source of the version. An empty string is not written.
    pub fn with_software_source(self, source: impl Into<String>) -> Self {
        self.with_nonempty_annotation(software::SOURCE, source.into())
    }

    fn with_nonempty_annotation(self, key: &str, value: String) -> Self {
        let value = value.trim();
        if value.is_empty() {
            self
        } else {
            // Values have a size limit: an over-long value is truncated at a character boundary, so one abnormal version string does not make the whole declaration fail.
            let mut end = value.len().min(MAX_VALUE_BYTES);
            while !value.is_char_boundary(end) {
                end -= 1;
            }
            self.with_annotation(key, &value[..end])
        }
    }

    /// Version of the IME software; `None` if not reported.
    pub fn software_version(&self) -> Option<&str> {
        self.annotations.get(software::VERSION).map(String::as_str).filter(|v| !v.is_empty())
    }

    /// Version of the data used by the IME; `None` if not reported.
    pub fn software_data_version(&self) -> Option<&str> {
        self.annotations.get(software::DATA_VERSION).map(String::as_str).filter(|v| !v.is_empty())
    }

    /// Source of the version; `None` if not reported.
    pub fn software_source(&self) -> Option<&str> {
        self.annotations.get(software::SOURCE).map(String::as_str).filter(|v| !v.is_empty())
    }

    /// Declares a feature; the revision number is the current value in the registry. Unregistered keys are written as revision 1.
    pub fn with_feature(self, key: &str) -> Self {
        let revision = feature::revision_of(key).unwrap_or(1);
        self.with_annotation(key, revision.to_string())
    }

    /// Declares it only when the condition is true.
    pub fn with_feature_if(self, condition: bool, key: &str) -> Self {
        if condition {
            self.with_feature(key)
        } else {
            self
        }
    }

    /// Declares pinyin or voice.
    pub fn with_capability(self, capability: Capability) -> Self {
        self.with_feature(capability.feature_key())
    }

    /// Major version of the protocol; a declaration without a version is treated as 0 (incompatible).
    pub fn protocol_major(&self) -> u32 {
        self.protocol.as_ref().map_or(0, |p| p.major)
    }

    pub fn protocol_minor(&self) -> u32 {
        self.protocol.as_ref().map_or(0, |p| p.minor)
    }

    /// Revision number of this feature in the annotations. None if absent, not a positive integer, or 0.
    pub fn feature_revision(&self, key: &str) -> Option<u32> {
        let revision: u32 = self.annotations.get(key)?.parse().ok()?;
        (revision > 0).then_some(revision)
    }

    /// This feature is declared, and its revision number is the one this implementation recognizes. The Gateway uses it to decide whether to use this feature.
    pub fn feature_enabled(&self, key: &str) -> bool {
        match (self.feature_revision(key), feature::revision_of(key)) {
            (Some(declared), Some(known)) => declared == known,
            _ => false,
        }
    }

    /// Declared priority of this capability (lower is higher priority). None if absent, or not an integer from 0 to [`param::MAX_PRIORITY`]; the reader
    /// treats it as [`param::DEFAULT_PRIORITY`].
    pub fn priority(&self, capability: Capability) -> Option<u32> {
        let value: u32 = self.annotations.get(capability.priority_key())?.parse().ok()?;
        (value <= param::MAX_PRIORITY).then_some(value)
    }

    /// Writes the priority of this capability.
    pub fn with_priority(self, capability: Capability, priority: u32) -> Self {
        self.with_annotation(capability.priority_key(), priority.to_string())
    }

    /// Declared core capabilities (pinyin, voice), only those whose revision numbers are recognized.
    pub fn capabilities(&self) -> Vec<Capability> {
        Capability::ALL
            .into_iter()
            .filter(|c| self.feature_enabled(c.feature_key()))
            .collect()
    }

    /// Checks the declaration against the spec. Returns an empty list when there are no problems.
    pub fn validate(&self) -> Vec<Issue> {
        let mut issues = Vec::new();

        match &self.protocol {
            None => issues.push(Issue::error(None, "missing protocol (protocol version)")),
            Some(p) if p.major == 0 => {
                issues.push(Issue::error(None, "protocol.major must not be 0"));
            }
            Some(_) => {}
        }
        if self.engine_id.trim().is_empty() {
            issues.push(Issue::error(None, "engine_id must not be empty"));
        }
        if self.engine_version.is_empty() {
            issues.push(Issue::warn(None, "engine_version is not filled in"));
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
                format!("labels and annotations total {total} bytes, over the limit of {MAX_TOTAL_BYTES}"),
            ));
        }

        for key in self.labels.keys() {
            check_key(key, &mut issues);
            if reserved(key) && !label::KNOWN.contains(&key.as_str()) {
                issues.push(Issue::warn(Some(key), "this label is not registered under pinshuo.dev; it may be misspelled"));
            }
        }
        for (key, value) in &self.labels {
            if value.len() > MAX_VALUE_BYTES {
                issues.push(Issue::error(Some(key), format!("value exceeds {MAX_VALUE_BYTES} bytes")));
            }
        }
        for (key, value) in &self.annotations {
            check_key(key, &mut issues);
            if value.len() > MAX_VALUE_BYTES {
                issues.push(Issue::error(Some(key), format!("value exceeds {MAX_VALUE_BYTES} bytes")));
            }
            if let Some(name) = key.strip_prefix("feature.pinshuo.dev/") {
                let _ = name;
                match feature::revision_of(key) {
                    None => issues.push(Issue::warn(
                        Some(key),
                        "this feature is not registered under feature.pinshuo.dev; it may be misspelled",
                    )),
                    Some(known) => match value.parse::<u32>() {
                        Ok(0) | Err(_) => issues.push(Issue::error(
                            Some(key),
                            format!("feature value must be a positive integer revision number, received {value:?}"),
                        )),
                        Ok(declared) if declared != known => issues.push(Issue::warn(
                            Some(key),
                            format!("declared revision {declared} is not the {known} the Gateway recognizes; it will be ignored"),
                        )),
                        Ok(_) => {}
                    },
                }
            } else if key.starts_with("param.pinshuo.dev/") {
                // Parameter keys are registered per feature in features.md. Registered ones have their value format checked; unregistered ones only have the key format checked.
                if !param::KNOWN.contains(&key.as_str()) {
                    issues.push(Issue::warn(
                        Some(key),
                        "this parameter is not registered under param.pinshuo.dev; it may be misspelled",
                    ));
                } else if value.parse::<u32>().map_or(true, |v| v > param::MAX_PRIORITY) {
                    issues.push(Issue::warn(
                        Some(key),
                        format!("priority must be an integer from 0 to {}, received {value:?}; it will be ignored", param::MAX_PRIORITY),
                    ));
                }
            } else if key.starts_with("software.pinshuo.dev/") {
                // Software information is free text; only checks whether the key is registered.
                if !software::KNOWN.contains(&key.as_str()) {
                    issues.push(Issue::warn(
                        Some(key),
                        "this key is not registered under software.pinshuo.dev; it may be misspelled",
                    ));
                }
            } else if reserved(key) {
                issues.push(Issue::warn(
                    Some(key),
                    "a pinshuo.dev annotation should be under the feature., param. or software. subdomain",
                ));
            }
        }

        let has = |key: &str| self.feature_enabled(key);
        if !has(feature::PINYIN) && !has(feature::SPEECH) && !has(feature::TRANSLATION) {
            issues.push(Issue::error(None, "at least one of pinyin, voice or translation must be declared"));
        }
        let requires = [
            (feature::EXCLUSIVE, feature::PINYIN),
            (feature::EXCLUSIVE, feature::SPEECH),
            (feature::SPEECH_LEVEL, feature::SPEECH),
            (feature::AUDIO_INPUT, feature::SPEECH),
            (feature::UTTERANCE_ID, feature::SPEECH),
            (feature::VOCABULARY, feature::SPEECH),
            (feature::CANDIDATE_DEPTH, feature::PINYIN),
            (feature::KEY_BATCH, feature::PINYIN),
            (feature::SELF_LEARNING, feature::PINYIN),
        ];
        for (feature_key, needed) in requires {
            if has(feature_key) && !has(needed) {
                issues.push(Issue::error(
                    Some(feature_key),
                    format!("if declared, {needed} must also be declared"),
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
        issues.push(Issue::error(Some(key), "key must have a domain prefix (prefix/name)"));
        return;
    };
    if name.contains('/') {
        issues.push(Issue::error(Some(key), "a key may contain only one /"));
        return;
    }
    if prefix.is_empty() || prefix.len() > MAX_PREFIX_CHARS || !is_dns_name(prefix) {
        issues.push(Issue::error(Some(key), "the prefix must be a lowercase domain"));
    }
    if name.is_empty()
        || name.len() > MAX_NAME_CHARS
        || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
        || !name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        || !name.ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        issues.push(Issue::error(
            Some(key),
            "the name is made of lowercase letters, digits, - and ., starts and ends with a letter or digit, and is at most 63 characters",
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
