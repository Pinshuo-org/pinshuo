//! 全部检查。检查按后端自己的声明展开:声明了什么就查什么,没声明的只查"没有乱用"。
//!
//! 检查编号:D 声明,H 健康,P 拼音,S 语音,X 互斥。编号稳定,CI 和 `--require` 的输出按它引用。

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

/// 内置的内容检查:输入 nihao,候选里应有"你好"。
const DEFAULT_CONTENT: (&str, &str) = ("nihao", "你好");

/// 一次会话里推给后端的音频流:发送端和后端回来的流都要保持到会话结束。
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
            probe.skip("P0", Requirement::Must, "行为检查", "后端不是就绪状态,跳过拼音、语音和互斥检查");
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
    // ---- 记录结果 ----

    fn push(&mut self, id: &'static str, requirement: Requirement, status: Status, title: &'static str, detail: String) {
        self.checks.push(Check { id, requirement, status, title, detail });
    }

    fn pass(&mut self, id: &'static str, requirement: Requirement, title: &'static str) {
        self.push(id, requirement, Status::Pass, title, String::new());
    }

    fn skip(&mut self, id: &'static str, requirement: Requirement, title: &'static str, detail: &str) {
        self.push(id, requirement, Status::Skip, title, detail.to_string());
    }

    /// 条件成立记通过;不成立时,MUST 记失败,其余记警告。
    fn expect(&mut self, id: &'static str, requirement: Requirement, title: &'static str, ok: bool, detail: impl Into<String>) {
        let status = match (ok, requirement) {
            (true, _) => Status::Pass,
            (false, Requirement::Must) => Status::Fail,
            (false, _) => Status::Warn,
        };
        let detail = if ok { String::new() } else { detail.into() };
        self.push(id, requirement, status, title, detail);
    }

    /// 内容数据(候选、上屏文字)的显示:默认只给字数。
    fn text(&self, text: &str) -> String {
        if self.options.show_text {
            format!("{text:?}")
        } else {
            format!("{} 字", text.chars().count())
        }
    }

    fn session(&self, tag: &str) -> String {
        format!("probe-{}-{tag}", self.run_id)
    }

    fn limit(&self) -> Duration {
        self.options.timeout
    }

    /// 这一项能力要不要检查:按 profile 和声明。
    fn wanted(&mut self, declaration: &GetCapabilitiesResponse, capability: Capability) -> bool {
        let declared = declaration.feature_enabled(capability.feature_key());
        let (id, title) = match capability {
            Capability::Pinyin => ("D5", "声明了拼音"),
            Capability::Speech => ("D6", "声明了语音"),
        };
        match (self.options.profile, capability) {
            (Profile::Declaration, _) => false,
            (Profile::Auto, _) => declared,
            (Profile::Pinyin, Capability::Pinyin) | (Profile::Speech, Capability::Speech) | (Profile::Full, _) => {
                self.expect(id, Requirement::Must, title, declared, "profile 要求这项能力,后端没有声明");
                declared
            }
            _ => false,
        }
    }

    // ---- 声明与健康 ----

    async fn declaration(&mut self, report: &mut Report) -> Option<GetCapabilitiesResponse> {
        let mut client = self.client.clone();
        let limit = self.limit();
        let response = tokio::time::timeout(limit, client.get_capabilities(GetCapabilitiesRequest {})).await;
        let declaration = match response {
            Err(_) => {
                self.push("D1", Requirement::Must, Status::Fail, "GetCapabilities 有应答", format!("超过 {} 毫秒没有应答", limit.as_millis()));
                return None;
            }
            Ok(Err(status)) => {
                self.push("D1", Requirement::Must, Status::Fail, "GetCapabilities 有应答", crate::reply::describe_status(&status));
                return None;
            }
            Ok(Ok(r)) => r.into_inner(),
        };
        self.pass("D1", Requirement::Must, "GetCapabilities 有应答");

        report.engine_id = declaration.engine_id.clone();
        report.engine_version = declaration.engine_version.clone();
        report.protocol = format!("{}.{}", declaration.protocol_major(), declaration.protocol_minor());

        let major = declaration.protocol_major();
        self.expect(
            "D2",
            Requirement::Must,
            "协议主版本相同",
            major == ENGINE_PROTOCOL_MAJOR,
            format!("后端主版本 {major},本程序校验主版本 {ENGINE_PROTOCOL_MAJOR}"),
        );

        let issues = declaration.validate();
        let errors: Vec<_> = issues.iter().filter(|i| i.level == Level::Error).collect();
        let warnings: Vec<_> = issues.iter().filter(|i| i.level == Level::Warn).collect();
        self.expect("D3", Requirement::Must, "声明符合规范", errors.is_empty(), join_issues(&errors));
        self.expect("D4", Requirement::Should, "声明没有可疑之处", warnings.is_empty(), join_issues(&warnings));

        self.expectations(&declaration);
        Some(declaration)
    }

    /// `--require`:声明里必须有的注解或标签。
    fn expectations(&mut self, declaration: &GetCapabilitiesResponse) {
        let wanted: Vec<Expectation> = self.options.require.clone();
        for Expectation { key, value } in wanted {
            let actual = declaration.annotations.get(&key).or_else(|| declaration.labels.get(&key));
            let ok = match (&value, actual) {
                (_, None) => false,
                (None, Some(_)) => true,
                (Some(v), Some(a)) => v == a,
            };
            let title = "声明满足 --require";
            let detail = match (&value, actual) {
                (_, None) => format!("没有声明 {key}"),
                (Some(v), Some(a)) => format!("{key} 应为 {v:?},实际 {a:?}"),
                _ => String::new(),
            };
            self.expect("D7", Requirement::Must, title, ok, detail);
        }
    }

    /// 健康。返回后端是否可以接收会话。
    async fn health(&mut self, declaration: &GetCapabilitiesResponse) -> bool {
        let mut client = self.client.clone();
        let limit = self.limit();
        let response = match tokio::time::timeout(limit, client.get_health(GetHealthRequest {})).await {
            Err(_) => {
                self.push("H1", Requirement::Must, Status::Fail, "GetHealth 返回合法状态", format!("超过 {} 毫秒没有应答", limit.as_millis()));
                return false;
            }
            Ok(Err(status)) => {
                self.push("H1", Requirement::Must, Status::Fail, "GetHealth 返回合法状态", format!("gRPC {:?}", status.code()));
                return false;
            }
            Ok(Ok(r)) => r.into_inner(),
        };
        let state = HealthState::try_from(response.state).unwrap_or(HealthState::Unspecified);
        let reason = HealthReason::try_from(response.reason).unwrap_or(HealthReason::Unspecified);
        let valid = state != HealthState::Unspecified && reason != HealthReason::Unspecified;
        self.expect("H1", Requirement::Must, "GetHealth 返回合法状态", valid, "state 或 reason 是 UNSPECIFIED");
        if state == HealthState::Ready {
            self.expect("H2", Requirement::Should, "就绪时原因是 NONE", reason == HealthReason::None, format!("就绪时原因是 {}", reason.as_str_name()));
        } else {
            self.push("H2", Requirement::Should, Status::Warn, "后端就绪", format!("状态 {},原因 {}", state.as_str_name(), reason.as_str_name()));
        }
        if declaration.feature_enabled(feature::RESOURCE_USAGE) {
            // 声明了就要带读数:至少内存读得到(读 cgroup,容器里一定有);读不到时还在启动之类的状态下也可以不带,所以只是 SHOULD。
            let readable = response.resources.as_ref().is_some_and(|r| r.sampled_at_unix_ms > 0 && r.memory_bytes > 0);
            self.expect("H3", Requirement::Should, "声明了 resource-usage 就带资源读数(读数时刻和内存)", readable, "GetHealth 没有带 resources,或读数时刻、内存为 0");
        }
        valid && state != HealthState::Unavailable
    }

    /// 没声明的可选 rpc 应该返回 UNIMPLEMENTED(Gateway 不会调用它们)。
    async fn undeclared(&mut self, declaration: &GetCapabilitiesResponse) {
        if self.options.profile == Profile::Declaration {
            return;
        }
        let limit = self.limit();
        let session = self.session("u");
        if !declaration.feature_enabled(feature::VOCABULARY) {
            let mut c = self.client.clone();
            let r = call(limit, c.set_vocabulary(SetVocabularyRequest { phrases: vec![] })).await;
            self.expect("D8", Requirement::Should, "没声明词表时 SetVocabulary 是 UNIMPLEMENTED", matches!(r, Reply::Unimplemented), r.describe());
        }
        if !declaration.feature_enabled(feature::CANDIDATE_DEPTH) {
            let mut c = self.client.clone();
            let r = call(limit, c.pinyin_candidates(PinyinCandidatesRequest { session_id: session, snapshot: 1, pages: 1 })).await;
            self.expect("D9", Requirement::Should, "没声明读深时 PinyinCandidates 是 UNIMPLEMENTED", matches!(r, Reply::Unimplemented), r.describe());
        }
    }

    // ---- 拼音 ----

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

    /// 逐个字母输入,返回最后一次的结果;中途任何一步不是成功就返回那一步。
    async fn type_word(&mut self, session: &str, word: &str, page_size: u32) -> Reply<PinyinResult> {
        let mut last = Reply::Failed("没有输入".to_string());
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

        // P1 / P2:参数校验。
        let r = self.key("", VK_A, 0).await;
        self.expect("P1", Requirement::Must, "空 session_id 返回 INVALID_REQUEST", r.is_business(ErrorCode::InvalidRequest), r.describe());
        for vk in [0u32, 255] {
            let r = self.key(&a, vk, 0).await;
            if !r.is_business(ErrorCode::InvalidKey) {
                self.expect("P2", Requirement::Must, "virtual_key 越界返回 INVALID_KEY", false, format!("virtual_key {vk}:{}", r.describe()));
                let _ = self.reset(&a).await;
                break;
            }
            if vk == 255 {
                self.pass("P2", Requirement::Must, "virtual_key 越界返回 INVALID_KEY");
            }
        }

        // P3:输入一串拼音,得到预编辑和候选。
        let word = "nihao";
        let result = match self.type_word(&a, word, 0).await {
            Reply::Ok(result) => result,
            other => {
                self.expect("P3", Requirement::Must, "输入拼音得到组词结果", false, other.describe());
                let _ = self.reset(&a).await;
                self.skip("P4", Requirement::Must, "候选", "没有组词结果");
                return;
            }
        };
        let code = PinyinCode::try_from(result.code).unwrap_or(PinyinCode::Unspecified);
        self.expect("P3", Requirement::Must, "输入拼音得到组词结果", code == PinyinCode::Composing, format!("返回 {}", code.as_str_name()));
        let preedit_plain: String = result.preedit.chars().filter(|c| *c != '\'').collect();
        self.expect(
            "P4",
            Requirement::Should,
            "预编辑就是输入的拼音(撇号除外)",
            preedit_plain.eq_ignore_ascii_case(word),
            if self.options.show_text { format!("预编辑 {:?}", result.preedit) } else { format!("预编辑 {} 字符", result.preedit.chars().count()) },
        );
        let Some(list) = result.candidates.clone().filter(|l| !l.texts.is_empty()) else {
            self.expect("P5", Requirement::Must, "有候选和快照", false, "组词中没有候选");
            let _ = self.reset(&a).await;
            return;
        };
        self.candidate_list(&list, "P5");

        // P6:页大小按请求生效。
        let _ = self.reset(&a).await;
        let page = match self.type_word(&a, "ni", 3).await {
            Reply::Ok(res) => Ok(res.candidates.map_or(0, |l| l.page_size)),
            other => Err(other.describe()),
        };
        match page {
            Ok(page) => self.expect("P6", Requirement::Should, "候选页大小按请求生效", page == 3, format!("请求 3,返回 {page}")),
            Err(detail) => self.expect("P6", Requirement::Should, "候选页大小按请求生效", false, detail),
        }
        let _ = self.reset(&a).await;

        // P7 / P8:无效候选和过期快照。
        let result = self.type_word(&a, word, 0).await.ok();
        if let Some(list) = result.and_then(|r| r.candidates) {
            let bad_index = list.texts.len() as u32 + 100;
            let r = self.select(&a, list.snapshot, bad_index).await;
            self.expect("P7", Requirement::Must, "候选下标越界返回 INVALID_CANDIDATE", r.is_business(ErrorCode::InvalidCandidate), r.describe());
            let r = self.select(&a, list.snapshot + 1_000_000, 0).await;
            self.expect("P8", Requirement::Must, "未知快照返回 STALE_SNAPSHOT", r.is_business(ErrorCode::StaleSnapshot), r.describe());
        } else {
            self.skip("P7", Requirement::Must, "候选下标越界返回 INVALID_CANDIDATE", "没有候选");
            self.skip("P8", Requirement::Must, "未知快照返回 STALE_SNAPSHOT", "没有候选");
        }

        // P9:选词直到上屏。
        self.commit_flow(&a).await;

        // P10:重置后旧快照失效。
        let list = self.type_word(&a, "ni", 0).await.ok().and_then(|r| r.candidates);
        let reset = self.reset(&a).await;
        self.expect("P10", Requirement::Must, "PinyinReset 成功", matches!(reset, Reply::Ok(())), reset.describe());
        if let Some(list) = list {
            let r = self.select(&a, list.snapshot, 0).await;
            self.expect("P11", Requirement::Must, "重置后旧快照返回 STALE_SNAPSHOT", r.is_business(ErrorCode::StaleSnapshot), r.describe());
        } else {
            self.skip("P11", Requirement::Must, "重置后旧快照返回 STALE_SNAPSHOT", "没有候选");
        }

        // P12:读深。
        if depth {
            self.depth(&a).await;
        }

        // P13:内容。
        self.content(&a, depth).await;
        let _ = self.reset(&a).await;
    }

    /// 候选表的结构检查。
    fn candidate_list(&mut self, list: &CandidateList, id: &'static str) {
        let ok = list.snapshot > 0
            && (1..=9).contains(&list.page_size)
            && (list.consumed_lens.is_empty() || list.consumed_lens.len() == list.texts.len());
        self.expect(
            id,
            Requirement::Must,
            "候选表:快照号大于 0、页大小 1 到 9、consumed_lens 为空或与 texts 等长",
            ok,
            format!(
                "快照 {},页大小 {},候选 {} 项,consumed_lens {} 项",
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
                self.expect("P9", Requirement::Must, "选首选词直到上屏", false, "选词前没有候选");
                return;
            };
            match self.select(session, list.snapshot, 0).await {
                Reply::Ok(result) => {
                    let code = PinyinCode::try_from(result.code).unwrap_or(PinyinCode::Unspecified);
                    match code {
                        PinyinCode::Committed => {
                            let ok = !result.commit_text.is_empty();
                            let detail = format!("上屏 {}", self.text(&result.commit_text));
                            self.expect("P9", Requirement::Must, "选首选词直到上屏", ok, format!("COMMITTED 没有 commit_text({detail})"));
                            return;
                        }
                        PinyinCode::Composing => current = result.candidates,
                        other => {
                            self.expect("P9", Requirement::Must, "选首选词直到上屏", false, format!("选词返回 {}", other.as_str_name()));
                            return;
                        }
                    }
                }
                other => {
                    self.expect("P9", Requirement::Must, "选首选词直到上屏", false, other.describe());
                    return;
                }
            }
        }
        self.expect("P9", Requirement::Must, "选首选词直到上屏", false, format!("选了 {MAX_COMMIT_STEPS} 次仍没有上屏"));
    }

    async fn depth(&mut self, session: &str) {
        let _ = self.reset(session).await;
        let Some(list) = self.type_word(session, "shi", 0).await.ok().and_then(|r| r.candidates) else {
            self.skip("P12", Requirement::Must, "读深:只在后面追加", "没有候选");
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
                    "读深:快照号不变,候选表只在后面追加",
                    same && prefix && lens_ok,
                    format!("快照相同 {same},前缀一致 {prefix},consumed_lens 合法 {lens_ok}"),
                );
            }
            other => self.expect("P12", Requirement::Must, "读深:快照号不变,候选表只在后面追加", false, other.describe()),
        }
        let mut c = self.client.clone();
        let r = call(self.limit(), c.pinyin_candidates(PinyinCandidatesRequest { session_id: session.to_string(), snapshot: list.snapshot + 1_000_000, pages: 1 })).await;
        self.expect("P13", Requirement::Must, "读深:未知快照返回 STALE_SNAPSHOT", r.is_business(ErrorCode::StaleSnapshot), r.describe());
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
            let shown = if self.options.show_text { format!("{pinyin} → {expected}") } else { format!("{} 个字母 → {} 字", pinyin.len(), expected.chars().count()) };
            self.expect("P14", Requirement::Should, "内容:候选里有预期的词", found, format!("候选里没有预期的词({shown})"));
        }
    }

    // ---- 语音 ----

    async fn speech(&mut self, declaration: &GetCapabilitiesResponse) {
        let limit = self.limit();
        let a = self.session("a");
        self.cancel_speech(&a).await;

        let mut c = self.client.clone();
        let r = call(limit, c.speech_press(SpeechPressRequest { session_id: String::new() })).await;
        self.expect("S1", Requirement::Must, "空 session_id 返回 INVALID_REQUEST", r.is_business(ErrorCode::InvalidRequest), r.describe());

        // S2:按下。
        let mut c = self.client.clone();
        let r = call(limit, c.speech_press(SpeechPressRequest { session_id: a.clone() })).await;
        if !matches!(r, Reply::Ok(())) {
            self.expect("S2", Requirement::Must, "SpeechPress 成功", false, r.describe());
            return;
        }
        self.pass("S2", Requirement::Must, "SpeechPress 成功");

        // 声明了 audio-input 的后端自己不录音:按下之后由本程序当 Gateway 推一小段静音(按住的时间),否则引擎没有音频可识别,
        // 会在松开后报没有音频(S6 失败)。流在松开前收尾(end),整个会话结束前保持打开。
        let audio = if declaration.feature_enabled(feature::AUDIO_INPUT) {
            self.push_silence(&a).await
        } else {
            None
        };

        // S3:电平。
        let mut c = self.client.clone();
        let level = call(limit, c.speech_level(SpeechLevelRequest { session_id: a.clone() })).await;
        if declaration.feature_enabled(feature::SPEECH_LEVEL) {
            match level {
                Reply::Ok(l) => self.expect("S3", Requirement::Must, "录音中 SpeechLevel 在 0 到 1 之间", (0.0..=1.0).contains(&l.level), format!("电平 {}", l.level)),
                other => self.expect("S3", Requirement::Must, "录音中 SpeechLevel 在 0 到 1 之间", false, other.describe()),
            }
        } else {
            self.expect("S3", Requirement::Should, "没声明电平时 SpeechLevel 是 UNIMPLEMENTED", matches!(level, Reply::Unimplemented), level.describe());
        }

        // S4:没松键就确认,不能成功。
        let mut c = self.client.clone();
        let r = call(limit, c.speech_ack(SpeechAckRequest { session_id: a.clone() })).await;
        self.expect("S4", Requirement::Should, "未松键就 SpeechAck 返回 FINAL_NOT_READY", r.is_business(ErrorCode::FinalNotReady), r.describe());

        // S5:按住一会儿(给真实引擎连上麦克风的时间),再松开并轮询到结束。
        tokio::time::sleep(self.options.speech_hold).await;
        if let Some(audio) = &audio {
            let _ = audio.tx.send(SpeechAudioIn { msg: Some(speech_audio_in::Msg::End(SpeechAudioEnd { total: audio.total })) }).await;
        }
        let mut c = self.client.clone();
        let r = call(limit, c.speech_release(SpeechReleaseRequest { session_id: a.clone() })).await;
        if !matches!(r, Reply::Ok(())) {
            self.expect("S5", Requirement::Must, "SpeechRelease 成功", false, r.describe());
            self.cancel_speech(&a).await;
            return;
        }
        self.pass("S5", Requirement::Must, "SpeechRelease 成功");
        self.poll_to_end(&a).await;
        drop(audio);
        self.cancel_speech(&a).await;

        // S9:取消后会话不存在。
        let mut c = self.client.clone();
        let r = call(limit, c.speech_press(SpeechPressRequest { session_id: a.clone() })).await;
        if matches!(r, Reply::Ok(())) {
            let mut c = self.client.clone();
            let cancel = call(limit, c.speech_cancel(SpeechCancelRequest { session_id: a.clone() })).await;
            self.expect("S9", Requirement::Must, "SpeechCancel 成功", matches!(cancel, Reply::Ok(())), cancel.describe());
            let mut c = self.client.clone();
            let poll = call(limit, c.speech_poll(SpeechPollRequest { session_id: a.clone() })).await;
            self.expect("S10", Requirement::Should, "取消后 SpeechPoll 返回 UNKNOWN_SESSION", poll.is_business(ErrorCode::UnknownSession), poll.describe());
        } else {
            self.expect("S9", Requirement::Must, "SpeechCancel 成功", false, format!("取消前的 SpeechPress 失败:{}", r.describe()));
        }

        // S11:词表。
        let mut c = self.client.clone();
        let vocabulary = vec!["probe-term".to_string()];
        let sent = vocabulary.len() as u32;
        let r = call(limit, c.set_vocabulary(SetVocabularyRequest { phrases: vocabulary })).await;
        if declaration.feature_enabled(feature::VOCABULARY) {
            match r {
                Reply::Ok(result) => {
                    self.expect("S11", Requirement::Must, "SetVocabulary 采用的条数不超过下发的条数", result.accepted <= sent, format!("下发 {sent},采用 {}", result.accepted));
                    let mut c = self.client.clone();
                    let clear = call(limit, c.set_vocabulary(SetVocabularyRequest { phrases: vec![] })).await;
                    self.expect("S12", Requirement::Must, "空词表清空成功", matches!(clear, Reply::Ok(_)), clear.describe());
                }
                other => self.expect("S11", Requirement::Must, "SetVocabulary 采用的条数不超过下发的条数", false, other.describe()),
            }
        }

        self.audio_input(declaration).await;
    }

    /// 打开 SpeechAudio 流并推一小段静音(模拟 Gateway)。打不开就返回 None,后面的检查会如实失败。
    /// 返回的句柄在会话期间保持流打开,调用方在松开前发 `end`。
    async fn push_silence(&mut self, session: &str) -> Option<AudioPush> {
        const CHUNK: usize = 3200;
        // 按住时长对应的静音(16 kHz、16 位、单声道:每毫秒 32 字节),至少一块。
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

    /// S13、S14:音频输入(决策 0045)。声明了 `audio-input` 就按下、推一小段静音再收尾,流不应报错;没声明就应该是 UNIMPLEMENTED。
    /// 只检查流本身被接受,不检查识别结果(推的是静音)。
    async fn audio_input(&mut self, declaration: &GetCapabilitiesResponse) {
        let limit = self.limit();
        let a = self.session("a");
        self.cancel_speech(&a).await;
        let declared = declaration.feature_enabled(feature::AUDIO_INPUT);
        if declared {
            let mut c = self.client.clone();
            let r = call(limit, c.speech_press(SpeechPressRequest { session_id: a.clone() })).await;
            if !matches!(r, Reply::Ok(())) {
                self.expect("S13", Requirement::Must, "SpeechAudio 接受 open、chunk、end,流不报错", false, format!("按下失败:{}", r.describe()));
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
                    // 流应保持打开或正常结束;立刻报错(例如不认识格式)算失败。
                    let mut inbound = response.into_inner();
                    match tokio::time::timeout(Duration::from_millis(300), inbound.message()).await {
                        Ok(Err(status)) => (false, format!("流报错 {:?}", status.code())),
                        _ => (true, "流被接受".to_string()),
                    }
                }
                Ok(Err(status)) => (false, format!("打不开流 {:?}", status.code())),
                Err(_) => (false, "打开流超时".to_string()),
            };
            self.expect("S13", Requirement::Must, "SpeechAudio 接受 open、chunk、end,流不报错", ok, detail);
            drop(tx);
            self.cancel_speech(&a).await;
        } else {
            let unimplemented = matches!(&opened, Ok(Err(status)) if status.code() == Code::Unimplemented);
            let detail = match &opened {
                Ok(Ok(_)) => "流被接受".to_string(),
                Ok(Err(status)) => format!("{:?}", status.code()),
                Err(_) => "超时".to_string(),
            };
            self.expect("S14", Requirement::Should, "没声明 audio-input 时 SpeechAudio 是 UNIMPLEMENTED", unimplemented, detail);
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
                    Some(SpeechState::Pending(_)) => seen.push("待定"),
                    Some(SpeechState::Draft(_)) => seen.push("草稿"),
                    Some(SpeechState::FinalResult(f)) => {
                        let nonempty = !f.text.is_empty();
                        self.expect("S6", Requirement::Must, "SpeechPoll 到达 final 且文字非空", nonempty, "final 的文字为空");
                        let mut c = self.client.clone();
                        let ack = call(limit, c.speech_ack(SpeechAckRequest { session_id: session.to_string() })).await;
                        self.expect("S7", Requirement::Must, "读到 final 后 SpeechAck 成功", matches!(ack, Reply::Ok(())), ack.describe());
                        let mut c = self.client.clone();
                        let after = call(limit, c.speech_poll(SpeechPollRequest { session_id: session.to_string() })).await;
                        self.expect("S8", Requirement::Should, "确认后会话结束(SpeechPoll 返回 UNKNOWN_SESSION)", after.is_business(ErrorCode::UnknownSession), after.describe());
                        finished = true;
                        break;
                    }
                    Some(SpeechState::NoSpeech(_)) => {
                        self.pass("S6", Requirement::Must, "SpeechPoll 到达 final 或 no_speech");
                        self.push("S7", Requirement::Must, Status::Skip, "读到 final 后 SpeechAck 成功", "引擎判定无语音,会话已结束,不需要确认".to_string());
                        finished = true;
                        break;
                    }
                    None => {
                        self.expect("S6", Requirement::Must, "SpeechPoll 返回了状态", false, "result 里没有状态");
                        return;
                    }
                },
                other => {
                    self.expect("S6", Requirement::Must, "SpeechPoll 成功", false, other.describe());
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
                "松开后在时限内到达 final 或 no_speech",
                format!("{} 秒内一直是 {}(没有声音输入时真实引擎可能一直待定;可用 --speech-timeout 调长)", self.options.speech_timeout.as_secs(), seen.last().copied().unwrap_or("无应答")),
            );
        }
    }

    // ---- 互斥 ----

    async fn exclusive(&mut self, declaration: &GetCapabilitiesResponse) {
        let limit = self.limit();
        let a = self.session("a");
        let b = self.session("b");
        let exclusive = declaration.feature_enabled(feature::EXCLUSIVE);
        let _ = self.reset(&a).await;
        self.cancel_speech(&a).await;

        // 拼音占着引擎时,另一个会话的语音。
        // 有的引擎在刚用完语音之后的一小段时间里不收拼音键(返回 UNHANDLED),最多等 3 秒再试。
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
            let why = composing.map_or_else(|| started.describe(), |c| format!("返回 {}", c.as_str_name()));
            self.skip("X1", Requirement::Must, "互斥:拼音占用时别的会话按下语音", &format!("拼音没有进入组词:{why}"));
        } else {
            let mut c = self.client.clone();
            let r = call(limit, c.speech_press(SpeechPressRequest { session_id: b.clone() })).await;
            if exclusive {
                self.expect("X1", Requirement::Must, "互斥:拼音占用时别的会话按下语音返回 ENGINE_HELD_BY_PINYIN", r.is_business(ErrorCode::EngineHeldByPinyin), r.describe());
            } else {
                self.expect("X1", Requirement::Should, "不互斥:拼音和别的会话的语音可以并存", matches!(r, Reply::Ok(())), r.describe());
            }
            self.cancel_speech(&b).await;
        }
        let _ = self.reset(&a).await;

        // 语音占着引擎时的拼音。
        let mut c = self.client.clone();
        let r = call(limit, c.speech_press(SpeechPressRequest { session_id: a.clone() })).await;
        if !matches!(r, Reply::Ok(())) {
            self.skip("X2", Requirement::Must, "互斥:语音占用时拼音按键", &format!("语音没有按下:{}", r.describe()));
            return;
        }
        let same = self.key(&a, VK_A, 0).await;
        self.expect("X2", Requirement::Must, "同一会话语音未结束时拼音按键返回 SESSION_SPEECH_IN_PROGRESS", same.is_business(ErrorCode::SessionSpeechInProgress), same.describe());
        let other = self.key(&b, VK_A, 0).await;
        if exclusive {
            self.expect("X3", Requirement::Must, "互斥:语音占用时别的会话拼音按键返回 ENGINE_HELD_BY_SPEECH", other.is_business(ErrorCode::EngineHeldBySpeech), other.describe());
        } else {
            self.expect("X3", Requirement::Should, "不互斥:语音和别的会话的拼音可以并存", other.ok_ref().is_some(), other.describe());
        }
        let _ = self.reset(&b).await;
        self.cancel_speech(&a).await;
    }
}

fn join_issues(issues: &[&pinshuo_proto::Issue]) -> String {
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
