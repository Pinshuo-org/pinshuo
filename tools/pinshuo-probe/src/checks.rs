//! All checks. Checks are expanded from the backend's own declarations: what it declares is checked; what it does not declare is only checked for "no misuse".
//!
//! Check IDs: D declarations, H health, P pinyin, S speech, X mutual exclusion. The IDs are stable; CI and the `--require` output refer to them.

use std::time::{Duration, Instant};

use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::speech_poll_result::State as SpeechState;
use pinshuo_proto::engine::{
    speech_audio_in, AudioFormat, CandidateList, ErrorCode, GetCapabilitiesRequest, GetCapabilitiesResponse, GetHealthRequest,
    HealthReason, HealthState, KeyEvent, PinyinCandidatesRequest, PinyinCode, PinyinKeyRequest,
    PinyinResetRequest, PinyinResult, PinyinSelectRequest, SelectKey, SetVocabularyRequest,
    SpeechAckRequest, SpeechAudioChunk, SpeechAudioEnd, SpeechAudioIn, SpeechAudioOpen,
    SpeechCancelRequest, SpeechLevelRequest, SpeechPollRequest, SpeechPressRequest,
    SpeechReleaseRequest,
};
use pinshuo_proto::{feature, Capability, Level, ENGINE_PROTOCOL_MAJOR};
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::Channel;
use tonic::Code;

use crate::reply::{call, Reply};
use crate::{Check, Expectation, Options, Profile, Report, Requirement, Status};

type Client = EngineServiceClient<Channel>;

const VK_A: u32 = 0x41;
const MAX_COMMIT_STEPS: usize = 8;

/// Built-in content check: input nihao; the candidates should include "你好".
const DEFAULT_CONTENT: (&str, &str) = ("nihao", "你好");

/// The audio stream pushed to the backend in one session: both the sending side and the stream coming back from the backend must stay open until the session ends.
struct AudioPush {
    tx: tokio::sync::mpsc::Sender<SpeechAudioIn>,
    _inbound: tonic::Streaming<pinshuo_proto::engine::SpeechAudioOut>,
    total: u64,
}

pub async fn run(channel: Channel, target: &str, options: &Options) -> Report {
    let mut probe = Probe {
        client: EngineServiceClient::new(channel),
        options: options.clone(),
        checks: Vec::new(),
        run_id: std::process::id(),
    };
    let mut report = Report {
        target: target.to_string(),
        engine_id: String::new(),
        engine_version: String::new(),
        protocol: String::new(),
        checks: Vec::new(),
    };

    let declaration = probe.declaration(&mut report).await;
    if let Some(declaration) = declaration {
        let ready = probe.health(&declaration).await;
        let pinyin = probe.wanted(&declaration, Capability::Pinyin);
        let speech = probe.wanted(&declaration, Capability::Speech);
        probe.undeclared(&declaration).await;
        if ready {
            if pinyin {
                probe.pinyin(&declaration).await;
            }
            if speech {
                probe.speech(&declaration).await;
            }
            if pinyin && speech {
                probe.exclusive(&declaration).await;
            }
        } else if pinyin || speech {
            probe.skip("P0", Requirement::Must, "behavior checks", "backend is not ready; skipping pinyin, speech and mutual exclusion checks");
        }
    }
    report.checks = probe.checks;
    report
}

struct Probe {
    client: Client,
    options: Options,
    checks: Vec<Check>,
    run_id: u32,
}

impl Probe {
    // ---- record results ----

    fn push(&mut self, id: &'static str, requirement: Requirement, status: Status, title: &'static str, detail: String) {
        self.checks.push(Check { id, requirement, status, title, detail });
    }

    fn pass(&mut self, id: &'static str, requirement: Requirement, title: &'static str) {
        self.push(id, requirement, Status::Pass, title, String::new());
    }

    fn skip(&mut self, id: &'static str, requirement: Requirement, title: &'static str, detail: &str) {
        self.push(id, requirement, Status::Skip, title, detail.to_string());
    }

    /// Records a pass when the condition holds. When it does not, MUST records a failure and the rest record a warning.
    fn expect(&mut self, id: &'static str, requirement: Requirement, title: &'static str, ok: bool, detail: impl Into<String>) {
        let status = match (ok, requirement) {
            (true, _) => Status::Pass,
            (false, Requirement::Must) => Status::Fail,
            (false, _) => Status::Warn,
        };
        let detail = if ok { String::new() } else { detail.into() };
        self.push(id, requirement, status, title, detail);
    }

    /// Display of content data (candidates, committed text): by default only the character count is shown.
    fn text(&self, text: &str) -> String {
        if self.options.show_text {
            format!("{text:?}")
        } else {
            format!("{} chars", text.chars().count())
        }
    }

    fn session(&self, tag: &str) -> String {
        format!("probe-{}-{tag}", self.run_id)
    }

    fn limit(&self) -> Duration {
        self.options.timeout
    }

    /// Whether this capability is checked: by profile and declarations.
    fn wanted(&mut self, declaration: &GetCapabilitiesResponse, capability: Capability) -> bool {
        let declared = declaration.feature_enabled(capability.feature_key());
        let (id, title) = match capability {
            Capability::Pinyin => ("D5", "pinyin declared"),
            Capability::Speech => ("D6", "speech declared"),
        };
        match (self.options.profile, capability) {
            (Profile::Declaration, _) => false,
            (Profile::Auto, _) => declared,
            (Profile::Pinyin, Capability::Pinyin) | (Profile::Speech, Capability::Speech) | (Profile::Full, _) => {
                self.expect(id, Requirement::Must, title, declared, "profile requires this capability; the backend does not declare it");
                declared
            }
            _ => false,
        }
    }

    // ---- declarations and health ----

    async fn declaration(&mut self, report: &mut Report) -> Option<GetCapabilitiesResponse> {
        let mut client = self.client.clone();
        let limit = self.limit();
        let response = tokio::time::timeout(limit, client.get_capabilities(GetCapabilitiesRequest {})).await;
        let declaration = match response {
            Err(_) => {
                self.push("D1", Requirement::Must, Status::Fail, "GetCapabilities replies", format!("no reply within {} ms", limit.as_millis()));
                return None;
            }
            Ok(Err(status)) => {
                self.push("D1", Requirement::Must, Status::Fail, "GetCapabilities replies", crate::reply::describe_status(&status));
                return None;
            }
            Ok(Ok(r)) => r.into_inner(),
        };
        self.pass("D1", Requirement::Must, "GetCapabilities replies");

        report.engine_id = declaration.engine_id.clone();
        report.engine_version = declaration.engine_version.clone();
        report.protocol = format!("{}.{}", declaration.protocol_major(), declaration.protocol_minor());

        let major = declaration.protocol_major();
        self.expect(
            "D2",
            Requirement::Must,
            "protocol major version matches",
            major == ENGINE_PROTOCOL_MAJOR,
            format!("backend major version {major}, this program checks major version {ENGINE_PROTOCOL_MAJOR}"),
        );

        let issues = declaration.validate();
        let errors: Vec<_> = issues.iter().filter(|i| i.level == Level::Error).collect();
        let warnings: Vec<_> = issues.iter().filter(|i| i.level == Level::Warn).collect();
        self.expect("D3", Requirement::Must, "declarations conform to the spec", errors.is_empty(), join_issues(&errors));
        self.expect("D4", Requirement::Should, "declarations have nothing suspicious", warnings.is_empty(), join_issues(&warnings));

        self.expectations(&declaration);
        Some(declaration)
    }

    /// `--require`: annotations or labels that must be present in the declaration.
    fn expectations(&mut self, declaration: &GetCapabilitiesResponse) {
        let wanted: Vec<Expectation> = self.options.require.clone();
        for Expectation { key, value } in wanted {
            let actual = declaration.annotations.get(&key).or_else(|| declaration.labels.get(&key));
            let ok = match (&value, actual) {
                (_, None) => false,
                (None, Some(_)) => true,
                (Some(v), Some(a)) => v == a,
            };
            let title = "declarations satisfy --require";
            let detail = match (&value, actual) {
                (_, None) => format!("{key} not declared"),
                (Some(v), Some(a)) => format!("{key} should be {v:?}, actual {a:?}"),
                _ => String::new(),
            };
            self.expect("D7", Requirement::Must, title, ok, detail);
        }
    }

    /// Health. Returns whether the backend can accept sessions.
    async fn health(&mut self, declaration: &GetCapabilitiesResponse) -> bool {
        let mut client = self.client.clone();
        let limit = self.limit();
        let response = match tokio::time::timeout(limit, client.get_health(GetHealthRequest {})).await {
            Err(_) => {
                self.push("H1", Requirement::Must, Status::Fail, "GetHealth returns a valid state", format!("no reply within {} ms", limit.as_millis()));
                return false;
            }
            Ok(Err(status)) => {
                self.push("H1", Requirement::Must, Status::Fail, "GetHealth returns a valid state", format!("gRPC {:?}", status.code()));
                return false;
            }
            Ok(Ok(r)) => r.into_inner(),
        };
        let state = HealthState::try_from(response.state).unwrap_or(HealthState::Unspecified);
        let reason = HealthReason::try_from(response.reason).unwrap_or(HealthReason::Unspecified);
        let valid = state != HealthState::Unspecified && reason != HealthReason::Unspecified;
        self.expect("H1", Requirement::Must, "GetHealth returns a valid state", valid, "state or reason is UNSPECIFIED");
        if state == HealthState::Ready {
            self.expect("H2", Requirement::Should, "reason is NONE when ready", reason == HealthReason::None, format!("reason when ready is {}", reason.as_str_name()));
        } else {
            self.push("H2", Requirement::Should, Status::Warn, "backend ready", format!("state {}, reason {}", state.as_str_name(), reason.as_str_name()));
        }
        if declaration.feature_enabled(feature::RESOURCE_USAGE) {
            // If declared, readings must be included: at least memory must be readable (from cgroup, always present in a container). When it cannot be read, e.g. while still starting, it may be omitted, so this is only SHOULD.
            let readable = response.resources.as_ref().is_some_and(|r| r.sampled_at_unix_ms > 0 && r.memory_bytes > 0);
            self.expect("H3", Requirement::Should, "if resource-usage is declared, resource readings are included (reading time and memory)", readable, "GetHealth did not include resources, or the reading time or memory is 0");
        }
        valid && state != HealthState::Unavailable
    }

    /// Optional RPCs that are not declared should return UNIMPLEMENTED (the Gateway never calls them).
    async fn undeclared(&mut self, declaration: &GetCapabilitiesResponse) {
        if self.options.profile == Profile::Declaration {
            return;
        }
        let limit = self.limit();
        let session = self.session("u");
        if !declaration.feature_enabled(feature::VOCABULARY) {
            let mut c = self.client.clone();
            let r = call(limit, c.set_vocabulary(SetVocabularyRequest { phrases: vec![] })).await;
            self.expect("D8", Requirement::Should, "SetVocabulary is UNIMPLEMENTED when no vocabulary is declared", matches!(r, Reply::Unimplemented), r.describe());
        }
        if !declaration.feature_enabled(feature::CANDIDATE_DEPTH) {
            let mut c = self.client.clone();
            let r = call(limit, c.pinyin_candidates(PinyinCandidatesRequest { session_id: session, snapshot: 1, pages: 1 })).await;
            self.expect("D9", Requirement::Should, "PinyinCandidates is UNIMPLEMENTED when read depth is not declared", matches!(r, Reply::Unimplemented), r.describe());
        }
    }

    // ---- pinyin ----

    async fn key(&mut self, session: &str, vk: u32, page_size: u32) -> Reply<PinyinResult> {
        let mut c = self.client.clone();
        call(
            self.limit(),
            c.pinyin_key(PinyinKeyRequest {
                session_id: session.to_string(),
                key: Some(KeyEvent { virtual_key: vk, modifiers: None }),
                candidate_page_size: page_size,
                more_keys: Vec::new(),
            }),
        )
        .await
    }

    async fn reset(&mut self, session: &str) -> Reply<()> {
        let mut c = self.client.clone();
        call(self.limit(), c.pinyin_reset(PinyinResetRequest { session_id: session.to_string(), ..Default::default() })).await
    }

    async fn select(&mut self, session: &str, snapshot: u64, index: u32) -> Reply<PinyinResult> {
        let mut c = self.client.clone();
        call(
            self.limit(),
            c.pinyin_select(PinyinSelectRequest {
                session_id: session.to_string(),
                snapshot,
                index,
                select_key: SelectKey::Digit as i32,
            }),
        )
        .await
    }

    /// Types letter by letter and returns the last result; if any step in the middle is not a success, returns that step.
    async fn type_word(&mut self, session: &str, word: &str, page_size: u32) -> Reply<PinyinResult> {
        let mut last = Reply::Failed("no input".to_string());
        for ch in word.chars() {
            let vk = VK_A + (ch.to_ascii_lowercase() as u32 - 'a' as u32);
            last = self.key(session, vk, page_size).await;
            if last.ok_ref().is_none() {
                return last;
            }
        }
        last
    }

    async fn pinyin(&mut self, declaration: &GetCapabilitiesResponse) {
        let a = self.session("a");
        let depth = declaration.feature_enabled(feature::CANDIDATE_DEPTH);
        let _ = self.reset(&a).await;

        // P1 / P2: argument validation.
        let r = self.key("", VK_A, 0).await;
        self.expect("P1", Requirement::Must, "empty session_id returns INVALID_REQUEST", r.is_business(ErrorCode::InvalidRequest), r.describe());
        for vk in [0u32, 255] {
            let r = self.key(&a, vk, 0).await;
            if !r.is_business(ErrorCode::InvalidKey) {
                self.expect("P2", Requirement::Must, "virtual_key out of range returns INVALID_KEY", false, format!("virtual_key {vk}:{}", r.describe()));
                let _ = self.reset(&a).await;
                break;
            }
            if vk == 255 {
                self.pass("P2", Requirement::Must, "virtual_key out of range returns INVALID_KEY");
            }
        }

        // P3: type a pinyin string and get the pre-edit and candidates.
        let word = "nihao";
        let result = match self.type_word(&a, word, 0).await {
            Reply::Ok(result) => result,
            other => {
                self.expect("P3", Requirement::Must, "typing pinyin yields a composition result", false, other.describe());
                let _ = self.reset(&a).await;
                self.skip("P4", Requirement::Must, "candidates", "no composition result");
                return;
            }
        };
        let code = PinyinCode::try_from(result.code).unwrap_or(PinyinCode::Unspecified);
        self.expect("P3", Requirement::Must, "typing pinyin yields a composition result", code == PinyinCode::Composing, format!("returned {}", code.as_str_name()));
        let preedit_plain: String = result.preedit.chars().filter(|c| *c != '\'').collect();
        self.expect(
            "P4",
            Requirement::Should,
            "pre-edit is the typed pinyin (apostrophes excepted)",
            preedit_plain.eq_ignore_ascii_case(word),
            if self.options.show_text { format!("pre-edit {:?}", result.preedit) } else { format!("pre-edit {} chars", result.preedit.chars().count()) },
        );
        let Some(list) = result.candidates.clone().filter(|l| !l.texts.is_empty()) else {
            self.expect("P5", Requirement::Must, "has candidates and a snapshot", false, "no candidates while composing");
            let _ = self.reset(&a).await;
            return;
        };
        self.candidate_list(&list, "P5");

        // P6: page size takes effect as requested.
        let _ = self.reset(&a).await;
        let page = match self.type_word(&a, "ni", 3).await {
            Reply::Ok(res) => Ok(res.candidates.map_or(0, |l| l.page_size)),
            other => Err(other.describe()),
        };
        match page {
            Ok(page) => self.expect("P6", Requirement::Should, "candidate page size takes effect as requested", page == 3, format!("requested 3, returned {page}")),
            Err(detail) => self.expect("P6", Requirement::Should, "candidate page size takes effect as requested", false, detail),
        }
        let _ = self.reset(&a).await;

        // P7 / P8: invalid candidate and stale snapshot.
        let result = self.type_word(&a, word, 0).await.ok();
        if let Some(list) = result.and_then(|r| r.candidates) {
            let bad_index = list.texts.len() as u32 + 100;
            let r = self.select(&a, list.snapshot, bad_index).await;
            self.expect("P7", Requirement::Must, "candidate index out of range returns INVALID_CANDIDATE", r.is_business(ErrorCode::InvalidCandidate), r.describe());
            let r = self.select(&a, list.snapshot + 1_000_000, 0).await;
            self.expect("P8", Requirement::Must, "unknown snapshot returns STALE_SNAPSHOT", r.is_business(ErrorCode::StaleSnapshot), r.describe());
        } else {
            self.skip("P7", Requirement::Must, "candidate index out of range returns INVALID_CANDIDATE", "no candidates");
            self.skip("P8", Requirement::Must, "unknown snapshot returns STALE_SNAPSHOT", "no candidates");
        }

        // P9: select words until committed.
        self.commit_flow(&a).await;

        // P10: old snapshot is invalid after reset.
        let list = self.type_word(&a, "ni", 0).await.ok().and_then(|r| r.candidates);
        let reset = self.reset(&a).await;
        self.expect("P10", Requirement::Must, "PinyinReset succeeds", matches!(reset, Reply::Ok(())), reset.describe());
        if let Some(list) = list {
            let r = self.select(&a, list.snapshot, 0).await;
            self.expect("P11", Requirement::Must, "old snapshot after reset returns STALE_SNAPSHOT", r.is_business(ErrorCode::StaleSnapshot), r.describe());
        } else {
            self.skip("P11", Requirement::Must, "old snapshot after reset returns STALE_SNAPSHOT", "no candidates");
        }

        // P12: read depth.
        if depth {
            self.depth(&a).await;
        }

        // P13: content.
        self.content(&a, depth).await;
        let _ = self.reset(&a).await;
    }

    /// Structural check of the candidate table.
    fn candidate_list(&mut self, list: &CandidateList, id: &'static str) {
        let ok = list.snapshot > 0
            && (1..=9).contains(&list.page_size)
            && (list.consumed_lens.is_empty() || list.consumed_lens.len() == list.texts.len());
        self.expect(
            id,
            Requirement::Must,
            "candidate table: snapshot number greater than 0, page size 1 to 9, consumed_lens empty or the same length as texts",
            ok,
            format!(
                "snapshot {}, page size {}, {} candidates, {} consumed_lens entries",
                list.snapshot,
                list.page_size,
                list.texts.len(),
                list.consumed_lens.len()
            ),
        );
    }

    async fn commit_flow(&mut self, session: &str) {
        let mut current = self.type_word(session, "nihao", 0).await.ok().and_then(|r| r.candidates);
        for _ in 0..MAX_COMMIT_STEPS {
            let Some(list) = current.take() else {
                self.expect("P9", Requirement::Must, "select the first candidate until committed", false, "no candidates before selecting");
                return;
            };
            match self.select(session, list.snapshot, 0).await {
                Reply::Ok(result) => {
                    let code = PinyinCode::try_from(result.code).unwrap_or(PinyinCode::Unspecified);
                    match code {
                        PinyinCode::Committed => {
                            let ok = !result.commit_text.is_empty();
                            let detail = format!("committed {}", self.text(&result.commit_text));
                            self.expect("P9", Requirement::Must, "select the first candidate until committed", ok, format!("COMMITTED has no commit_text({detail})"));
                            return;
                        }
                        PinyinCode::Composing => current = result.candidates,
                        other => {
                            self.expect("P9", Requirement::Must, "select the first candidate until committed", false, format!("select returned {}", other.as_str_name()));
                            return;
                        }
                    }
                }
                other => {
                    self.expect("P9", Requirement::Must, "select the first candidate until committed", false, other.describe());
                    return;
                }
            }
        }
        self.expect("P9", Requirement::Must, "select the first candidate until committed", false, format!("selected {MAX_COMMIT_STEPS} times without committing"));
    }

    async fn depth(&mut self, session: &str) {
        let _ = self.reset(session).await;
        let Some(list) = self.type_word(session, "shi", 0).await.ok().and_then(|r| r.candidates) else {
            self.skip("P12", Requirement::Must, "read depth: only appended at the end", "no candidates");
            return;
        };
        let mut c = self.client.clone();
        let r = call(self.limit(), c.pinyin_candidates(PinyinCandidatesRequest { session_id: session.to_string(), snapshot: list.snapshot, pages: 3 })).await;
        match r {
            Reply::Ok(deeper) => {
                let same = deeper.snapshot == list.snapshot;
                let prefix = deeper.texts.len() >= list.texts.len() && deeper.texts[..list.texts.len()] == list.texts[..];
                let lens_ok = deeper.consumed_lens.is_empty() || deeper.consumed_lens.len() == deeper.texts.len();
                self.expect(
                    "P12",
                    Requirement::Must,
                    "read depth: snapshot number unchanged, candidate table only appended at the end",
                    same && prefix && lens_ok,
                    format!("same snapshot {same}, prefix consistent {prefix}, consumed_lens valid {lens_ok}"),
                );
            }
            other => self.expect("P12", Requirement::Must, "read depth: snapshot number unchanged, candidate table only appended at the end", false, other.describe()),
        }
        let mut c = self.client.clone();
        let r = call(self.limit(), c.pinyin_candidates(PinyinCandidatesRequest { session_id: session.to_string(), snapshot: list.snapshot + 1_000_000, pages: 1 })).await;
        self.expect("P13", Requirement::Must, "read depth: unknown snapshot returns STALE_SNAPSHOT", r.is_business(ErrorCode::StaleSnapshot), r.describe());
        let _ = self.reset(session).await;
    }

    async fn content(&mut self, session: &str, depth: bool) {
        let cases: Vec<(String, String)> = if self.options.expect_candidates.is_empty() {
            vec![(DEFAULT_CONTENT.0.to_string(), DEFAULT_CONTENT.1.to_string())]
        } else {
            self.options.expect_candidates.clone()
        };
        for (pinyin, expected) in cases {
            let _ = self.reset(session).await;
            let result = self.type_word(session, &pinyin, 0).await.ok();
            let mut texts = result.and_then(|r| r.candidates).map(|l| (l.snapshot, l.texts));
            if let (true, Some((snapshot, shallow))) = (depth, texts.clone()) {
                let mut c = self.client.clone();
                if let Reply::Ok(list) = call(self.limit(), c.pinyin_candidates(PinyinCandidatesRequest { session_id: session.to_string(), snapshot, pages: 3 })).await {
                    texts = Some((snapshot, list.texts));
                } else {
                    texts = Some((snapshot, shallow));
                }
            }
            let found = texts.as_ref().is_some_and(|(_, t)| t.contains(&expected));
            let shown = if self.options.show_text { format!("{pinyin} → {expected}") } else { format!("{} letters → {} chars", pinyin.len(), expected.chars().count()) };
            self.expect("P14", Requirement::Should, "content: expected word among the candidates", found, format!("no expected word among the candidates ({shown})"));
        }
    }

    // ---- speech ----

    async fn speech(&mut self, declaration: &GetCapabilitiesResponse) {
        let limit = self.limit();
        let a = self.session("a");
        self.cancel_speech(&a).await;

        let mut c = self.client.clone();
        let r = call(limit, c.speech_press(SpeechPressRequest { session_id: String::new(), utterance_id: String::new() })).await;
        self.expect("S1", Requirement::Must, "empty session_id returns INVALID_REQUEST", r.is_business(ErrorCode::InvalidRequest), r.describe());

        // S2: press.
        let mut c = self.client.clone();
        let r = call(limit, c.speech_press(SpeechPressRequest { session_id: a.clone(), utterance_id: String::new() })).await;
        if !matches!(r, Reply::Ok(())) {
            self.expect("S2", Requirement::Must, "SpeechPress succeeds", false, r.describe());
            return;
        }
        self.pass("S2", Requirement::Must, "SpeechPress succeeds");

        // A backend that declares audio-input does not record by itself: after the press, this program acts as the Gateway and pushes a short stretch of silence (for the hold time); otherwise the engine has no audio to recognize,
        // and it would report no audio after release (S6 fails). The stream is closed (end) before release and stays open until the whole session ends.
        let audio = if declaration.feature_enabled(feature::AUDIO_INPUT) {
            self.push_silence(&a).await
        } else {
            None
        };

        // S3: level.
        let mut c = self.client.clone();
        let level = call(limit, c.speech_level(SpeechLevelRequest { session_id: a.clone() })).await;
        if declaration.feature_enabled(feature::SPEECH_LEVEL) {
            match level {
                Reply::Ok(l) => self.expect("S3", Requirement::Must, "SpeechLevel is between 0 and 1 while recording", (0.0..=1.0).contains(&l.level), format!("level {}", l.level)),
                other => self.expect("S3", Requirement::Must, "SpeechLevel is between 0 and 1 while recording", false, other.describe()),
            }
        } else {
            self.expect("S3", Requirement::Should, "SpeechLevel is UNIMPLEMENTED when level is not declared", matches!(level, Reply::Unimplemented), level.describe());
        }

        // S4: acknowledging before release must not succeed.
        let mut c = self.client.clone();
        let r = call(limit, c.speech_ack(SpeechAckRequest { session_id: a.clone() })).await;
        self.expect("S4", Requirement::Should, "SpeechAck before release returns FINAL_NOT_READY", r.is_business(ErrorCode::FinalNotReady), r.describe());

        // S5: hold for a while (time for a real engine to open the microphone), then release and poll until it ends.
        tokio::time::sleep(self.options.speech_hold).await;
        if let Some(audio) = &audio {
            let _ = audio.tx.send(SpeechAudioIn { msg: Some(speech_audio_in::Msg::End(SpeechAudioEnd { total: audio.total })) }).await;
        }
        let mut c = self.client.clone();
        let r = call(limit, c.speech_release(SpeechReleaseRequest { session_id: a.clone() })).await;
        if !matches!(r, Reply::Ok(())) {
            self.expect("S5", Requirement::Must, "SpeechRelease succeeds", false, r.describe());
            self.cancel_speech(&a).await;
            return;
        }
        self.pass("S5", Requirement::Must, "SpeechRelease succeeds");
        self.poll_to_end(&a).await;
        drop(audio);
        self.cancel_speech(&a).await;

        // S9: session does not exist after cancel.
        let mut c = self.client.clone();
        let r = call(limit, c.speech_press(SpeechPressRequest { session_id: a.clone(), utterance_id: String::new() })).await;
        if matches!(r, Reply::Ok(())) {
            let mut c = self.client.clone();
            let cancel = call(limit, c.speech_cancel(SpeechCancelRequest { session_id: a.clone() })).await;
            self.expect("S9", Requirement::Must, "SpeechCancel succeeds", matches!(cancel, Reply::Ok(())), cancel.describe());
            let mut c = self.client.clone();
            let poll = call(limit, c.speech_poll(SpeechPollRequest { session_id: a.clone() })).await;
            self.expect("S10", Requirement::Should, "SpeechPoll after cancel returns UNKNOWN_SESSION", poll.is_business(ErrorCode::UnknownSession), poll.describe());
        } else {
            self.expect("S9", Requirement::Must, "SpeechCancel succeeds", false, format!("SpeechPress before cancel failed: {}", r.describe()));
        }

        // S11: vocabulary.
        let mut c = self.client.clone();
        let vocabulary = vec!["probe-term".to_string()];
        let sent = vocabulary.len() as u32;
        let r = call(limit, c.set_vocabulary(SetVocabularyRequest { phrases: vocabulary })).await;
        if declaration.feature_enabled(feature::VOCABULARY) {
            match r {
                Reply::Ok(result) => {
                    self.expect("S11", Requirement::Must, "SetVocabulary accepts no more entries than were sent", result.accepted <= sent, format!("sent {sent}, accepted {}", result.accepted));
                    let mut c = self.client.clone();
                    let clear = call(limit, c.set_vocabulary(SetVocabularyRequest { phrases: vec![] })).await;
                    self.expect("S12", Requirement::Must, "clearing with an empty vocabulary succeeds", matches!(clear, Reply::Ok(_)), clear.describe());
                }
                other => self.expect("S11", Requirement::Must, "SetVocabulary accepts no more entries than were sent", false, other.describe()),
            }
        }

        self.audio_input(declaration).await;
        self.utterance_id(declaration).await;
    }

    /// S15: utterance id (decision 0070). If `utterance-id` is declared, the id sent with the press must come back in a poll result, both while recording and after release.
    async fn utterance_id(&mut self, declaration: &GetCapabilitiesResponse) {
        if !declaration.feature_enabled(feature::UTTERANCE_ID) {
            return;
        }
        let limit = self.limit();
        let a = self.session("a");
        self.cancel_speech(&a).await;
        let id = "00000000-0000-4000-8000-0000000000a1".to_string();
        let mut c = self.client.clone();
        let r = call(limit, c.speech_press(SpeechPressRequest { session_id: a.clone(), utterance_id: id.clone() })).await;
        if !matches!(r, Reply::Ok(())) {
            self.expect("S15", Requirement::Must, "a poll result carries the utterance_id of the press", false, format!("press failed: {}", r.describe()));
            return;
        }
        let mut c = self.client.clone();
        let poll = call(limit, c.speech_poll(SpeechPollRequest { session_id: a.clone() })).await;
        let (ok, detail) = match &poll {
            Reply::Ok(result) => (result.utterance_id == id, if result.utterance_id.is_empty() { "empty".to_string() } else { "different id".to_string() }),
            other => (false, other.describe()),
        };
        self.expect("S15", Requirement::Must, "a poll result carries the utterance_id of the press", ok, detail);
        self.cancel_speech(&a).await;
    }

    /// Opens the SpeechAudio stream and pushes a short stretch of silence (simulating the Gateway). If it cannot be opened, returns None; the checks after it fail honestly.
    /// The returned handle keeps the stream open for the session; the caller sends `end` before release.
    async fn push_silence(&mut self, session: &str) -> Option<AudioPush> {
        const CHUNK: usize = 3200;
        // Silence for the hold time (16 kHz, 16-bit, mono: 32 bytes per millisecond), at least one chunk.
        let chunks = ((self.options.speech_hold.as_millis() as usize * 32) / CHUNK).max(1);
        let (tx, rx) = tokio::sync::mpsc::channel::<SpeechAudioIn>(chunks + 4);
        let open = SpeechAudioIn {
            msg: Some(speech_audio_in::Msg::Open(SpeechAudioOpen { session_id: session.to_string(), format: AudioFormat::PcmS16le16kMono as i32, start_offset: 0 })),
        };
        tx.send(open).await.ok()?;
        for i in 0..chunks {
            let chunk = SpeechAudioChunk { offset: (i * CHUNK) as u64, pcm: vec![0u8; CHUNK] };
            tx.send(SpeechAudioIn { msg: Some(speech_audio_in::Msg::Chunk(chunk)) }).await.ok()?;
        }
        let mut c = self.client.clone();
        let response = tokio::time::timeout(self.limit(), c.speech_audio(ReceiverStream::new(rx))).await.ok()?.ok()?;
        Some(AudioPush { tx, _inbound: response.into_inner(), total: (chunks * CHUNK) as u64 })
    }

    /// S13, S14: audio input (decision 0045). If `audio-input` is declared, press, push a short stretch of silence and then finish; the stream must not report an error. If not declared, it should be UNIMPLEMENTED.
    /// Only checks that the stream itself is accepted; does not check the recognition result (the input is silence).
    async fn audio_input(&mut self, declaration: &GetCapabilitiesResponse) {
        let limit = self.limit();
        let a = self.session("a");
        self.cancel_speech(&a).await;
        let declared = declaration.feature_enabled(feature::AUDIO_INPUT);
        if declared {
            let mut c = self.client.clone();
            let r = call(limit, c.speech_press(SpeechPressRequest { session_id: a.clone(), utterance_id: String::new() })).await;
            if !matches!(r, Reply::Ok(())) {
                self.expect("S13", Requirement::Must, "SpeechAudio accepts open, chunk and end without stream errors", false, format!("press failed: {}", r.describe()));
                return;
            }
        }
        const CHUNK: usize = 3200;
        let (tx, rx) = tokio::sync::mpsc::channel::<SpeechAudioIn>(8);
        let messages = [
            speech_audio_in::Msg::Open(SpeechAudioOpen { session_id: a.clone(), format: AudioFormat::PcmS16le16kMono as i32, start_offset: 0 }),
            speech_audio_in::Msg::Chunk(SpeechAudioChunk { offset: 0, pcm: vec![0u8; CHUNK] }),
            speech_audio_in::Msg::End(SpeechAudioEnd { total: CHUNK as u64 }),
        ];
        for msg in messages {
            let _ = tx.send(SpeechAudioIn { msg: Some(msg) }).await;
        }
        let mut c = self.client.clone();
        let opened = tokio::time::timeout(limit, c.speech_audio(ReceiverStream::new(rx))).await;
        if declared {
            let (ok, detail) = match opened {
                Ok(Ok(response)) => {
                    // The stream should stay open or end normally; an immediate error (e.g. unrecognized format) counts as a failure.
                    let mut inbound = response.into_inner();
                    match tokio::time::timeout(Duration::from_millis(300), inbound.message()).await {
                        Ok(Err(status)) => (false, format!("stream error {:?}", status.code())),
                        _ => (true, "stream accepted".to_string()),
                    }
                }
                Ok(Err(status)) => (false, format!("cannot open stream {:?}", status.code())),
                Err(_) => (false, "opening the stream timed out".to_string()),
            };
            self.expect("S13", Requirement::Must, "SpeechAudio accepts open, chunk and end without stream errors", ok, detail);
            drop(tx);
            self.cancel_speech(&a).await;
        } else {
            let unimplemented = matches!(&opened, Ok(Err(status)) if status.code() == Code::Unimplemented);
            let detail = match &opened {
                Ok(Ok(_)) => "stream accepted".to_string(),
                Ok(Err(status)) => format!("{:?}", status.code()),
                Err(_) => "timed out".to_string(),
            };
            self.expect("S14", Requirement::Should, "SpeechAudio is UNIMPLEMENTED when audio-input is not declared", unimplemented, detail);
        }
    }

    async fn cancel_speech(&mut self, session: &str) {
        let mut c = self.client.clone();
        let _ = call(self.limit(), c.speech_cancel(SpeechCancelRequest { session_id: session.to_string() })).await;
    }

    async fn poll_to_end(&mut self, session: &str) {
        let limit = self.limit();
        let deadline = Instant::now() + self.options.speech_timeout;
        let mut finished = false;
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            let mut c = self.client.clone();
            match call(limit, c.speech_poll(SpeechPollRequest { session_id: session.to_string() })).await {
                Reply::Ok(result) => match result.state {
                    Some(SpeechState::Pending(_)) => seen.push("pending"),
                    Some(SpeechState::Draft(_)) => seen.push("draft"),
                    Some(SpeechState::FinalResult(f)) => {
                        let nonempty = !f.text.is_empty();
                        self.expect("S6", Requirement::Must, "SpeechPoll reaches final with non-empty text", nonempty, "final text is empty");
                        let mut c = self.client.clone();
                        let ack = call(limit, c.speech_ack(SpeechAckRequest { session_id: session.to_string() })).await;
                        self.expect("S7", Requirement::Must, "SpeechAck succeeds after reading final", matches!(ack, Reply::Ok(())), ack.describe());
                        let mut c = self.client.clone();
                        let after = call(limit, c.speech_poll(SpeechPollRequest { session_id: session.to_string() })).await;
                        self.expect("S8", Requirement::Should, "session ends after acknowledgement (SpeechPoll returns UNKNOWN_SESSION)", after.is_business(ErrorCode::UnknownSession), after.describe());
                        finished = true;
                        break;
                    }
                    Some(SpeechState::NoSpeech(_)) => {
                        self.pass("S6", Requirement::Must, "SpeechPoll reaches final or no_speech");
                        self.push("S7", Requirement::Must, Status::Skip, "SpeechAck succeeds after reading final", "engine judged no speech; the session has ended and no acknowledgement is needed".to_string());
                        finished = true;
                        break;
                    }
                    None => {
                        self.expect("S6", Requirement::Must, "SpeechPoll returned a state", false, "no state in result");
                        return;
                    }
                },
                other => {
                    self.expect("S6", Requirement::Must, "SpeechPoll succeeds", false, other.describe());
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if !finished {
            self.push(
                "S6",
                Requirement::Should,
                Status::Warn,
                "final or no_speech reached within the time limit after release",
                format!("{} s it stayed {} (with no audio input a real engine may stay pending; lengthen with --speech-timeout)", self.options.speech_timeout.as_secs(), seen.last().copied().unwrap_or("no reply")),
            );
        }
    }

    // ---- mutual exclusion ----

    async fn exclusive(&mut self, declaration: &GetCapabilitiesResponse) {
        let limit = self.limit();
        let a = self.session("a");
        let b = self.session("b");
        let exclusive = declaration.feature_enabled(feature::EXCLUSIVE);
        let _ = self.reset(&a).await;
        self.cancel_speech(&a).await;

        // Speech in another session while pinyin holds the engine.
        // Some engines do not accept pinyin keys (they return UNHANDLED) for a short time right after speech was used; wait up to 3 seconds and retry.
        let mut started = self.key(&a, VK_A + ('n' as u32 - 'a' as u32), 0).await;
        for _ in 0..6 {
            if started.ok_ref().is_some_and(|r| r.code == PinyinCode::Composing as i32) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            started = self.key(&a, VK_A + ('n' as u32 - 'a' as u32), 0).await;
        }
        let composing = started.ok_ref().map(|r| PinyinCode::try_from(r.code).unwrap_or(PinyinCode::Unspecified));
        if composing != Some(PinyinCode::Composing) {
            let why = composing.map_or_else(|| started.describe(), |c| format!("returned {}", c.as_str_name()));
            self.skip("X1", Requirement::Must, "mutual exclusion: another session presses speech while pinyin is held", &format!("pinyin did not enter composition: {why}"));
        } else {
            let mut c = self.client.clone();
            let r = call(limit, c.speech_press(SpeechPressRequest { session_id: b.clone(), utterance_id: String::new() })).await;
            if exclusive {
                self.expect("X1", Requirement::Must, "mutual exclusion: another session presses speech while pinyin is held returns ENGINE_HELD_BY_PINYIN", r.is_business(ErrorCode::EngineHeldByPinyin), r.describe());
            } else {
                self.expect("X1", Requirement::Should, "not mutually exclusive: pinyin and speech in other sessions can coexist", matches!(r, Reply::Ok(())), r.describe());
            }
            self.cancel_speech(&b).await;
        }
        let _ = self.reset(&a).await;

        // Pinyin while speech holds the engine.
        let mut c = self.client.clone();
        let r = call(limit, c.speech_press(SpeechPressRequest { session_id: a.clone(), utterance_id: String::new() })).await;
        if !matches!(r, Reply::Ok(())) {
            self.skip("X2", Requirement::Must, "mutual exclusion: pinyin key while speech is held", &format!("speech was not pressed: {}", r.describe()));
            return;
        }
        let same = self.key(&a, VK_A, 0).await;
        self.expect("X2", Requirement::Must, "pinyin key in the same session while speech is not finished returns SESSION_SPEECH_IN_PROGRESS", same.is_business(ErrorCode::SessionSpeechInProgress), same.describe());
        let other = self.key(&b, VK_A, 0).await;
        if exclusive {
            self.expect("X3", Requirement::Must, "mutual exclusion: pinyin key in another session while speech is held returns ENGINE_HELD_BY_SPEECH", other.is_business(ErrorCode::EngineHeldBySpeech), other.describe());
        } else {
            self.expect("X3", Requirement::Should, "not mutually exclusive: speech and pinyin in other sessions can coexist", other.ok_ref().is_some(), other.describe());
        }
        let _ = self.reset(&b).await;
        self.cancel_speech(&a).await;
    }
}

pub(crate) fn join_issues(issues: &[&pinshuo_proto::Issue]) -> String {
    issues
        .iter()
        .map(|i| match &i.key {
            Some(key) => format!("{key}:{}", i.message),
            None => i.message.clone(),
        })
        .collect::<Vec<_>>()
        .join(";")
}

impl<T> Reply<T> {
    fn ok_ref(&self) -> Option<&T> {
        match self {
            Reply::Ok(v) => Some(v),
            _ => None,
        }
    }
}
