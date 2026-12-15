//! 假引擎的状态机:拼音组合与语音会话。同步、确定,不做任何 I/O。
//!
//! 引擎互斥(声明 exclusive 特性):同一时间只有一个拼音组合或一个语音会话占用引擎。
//! 占用冲突返回协议里的业务错误码,不排队、不等待。

use std::sync::{Mutex, MutexGuard};

use pinshuo_proto::engine::speech_poll_result::State as SpeechState;
use pinshuo_proto::engine::{
    CandidateList, EngineError, ErrorCode, GetCapabilitiesResponse,
    GetHealthResponse, HealthReason, HealthState as PbHealthState, KeyEvent, PinyinCode, ResourceUsage,
    PinyinResult, SelectKey, SpeechDraft, SpeechFinal, SpeechNoSpeech, SpeechPending,
    SpeechPollResult,
};
use pinshuo_proto::{feature, label, Capability};

use crate::config::{FakeConfig, HealthState};
use crate::lexicon::{candidates_with, syllables, Candidate, Extra};

/// 候选页大小的默认值(协议:0 表示默认 5)。
pub const DEFAULT_PAGE_SIZE: u32 = 5;

/// 一次业务拒绝:错误码加固定的说明文字。说明文字不含识别文字。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rejection {
    pub code: ErrorCode,
    pub message: &'static str,
}

impl Rejection {
    const fn new(code: ErrorCode, message: &'static str) -> Self {
        Self { code, message }
    }
}

impl From<Rejection> for EngineError {
    fn from(r: Rejection) -> Self {
        EngineError {
            code: r.code as i32,
            message: r.message.to_string(),
        }
    }
}

/// 拼音组合。同一时间最多一个。
#[derive(Debug)]
struct Composition {
    session_id: String,
    buffer: String,
    /// 预编辑用撇号分音节显示。
    apostrophes: bool,
    snapshot: u64,
    candidates: Vec<Candidate>,
    page_size: u32,
    /// 声明了读深(决策 0018):按键和选词结果只带第一页候选,更深的页要用 PinyinCandidates 读。
    first_page_only: bool,
}

#[derive(Debug)]
enum Phase {
    /// 按住录音中。
    Recording,
    /// 已松开,等待识别。polls 是松开后已返回的轮询次数。
    Awaiting { polls: u32 },
    /// 最终结果已返回,等待 ack。
    Final,
}

#[derive(Debug)]
struct Speech {
    session_id: String,
    phase: Phase,
    /// 已经回答过的输入电平次数,决定下一个电平值。
    level_calls: u32,
}

#[derive(Debug)]
struct State {
    /// 下一个快照号。从 1 开始,0 不是有效快照。
    next_snapshot: u64,
    pinyin: Option<Composition>,
    speech: Option<Speech>,
    /// 最近一次收到的词表,和收到的次数。
    vocabulary: Vec<String>,
    vocabulary_calls: u32,
    /// 收到的拼音按键和重置的次数(测试用,见 [`PinyinStats`])。
    key_calls: u64,
    reset_calls: u64,
    batch_calls: u64,
}

/// 拼音调用的统计,测试用:看 Gateway 到底向后端发了多少个键、重置了几次、后端里现在放着什么。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinyinStats {
    /// 收到的 `PinyinKey` 次数(含被拒绝的)。
    pub keys: u64,
    /// 收到的 `PinyinReset` 次数。
    pub resets: u64,
    /// 带了 `more_keys` 的 `PinyinKey` 请求次数(只有声明了 key-batch 才处理,才计数)。
    pub batches: u64,
    /// 后端里现在的组合:(会话 id, 已放的字母)。
    pub composing: Option<(String, String)>,
}

/// 语音轮询的一步结果。在持锁期间算好,之后再修改状态。
enum SpeechStep {
    Pending,
    Draft(String),
    Final,
    NoSpeech,
}

pub struct Engine {
    config: FakeConfig,
    state: Mutex<State>,
}

impl Engine {
    pub fn new(config: FakeConfig) -> Self {
        Self {
            config,
            state: Mutex::new(State {
                next_snapshot: 1,
                pinyin: None,
                speech: None,
                vocabulary: Vec::new(),
                vocabulary_calls: 0,
                key_calls: 0,
                reset_calls: 0,
                batch_calls: 0,
            }),
        }
    }

    pub fn declares(&self, capability: Capability) -> bool {
        self.config.declares(capability)
    }

    pub fn speech_level_declared(&self) -> bool {
        self.config.speech.level
    }

    pub fn capabilities(&self) -> GetCapabilitiesResponse {
        let mut declaration = GetCapabilitiesResponse::new(self.config.engine_id.clone())
            .with_engine_version(env!("CARGO_PKG_VERSION"))
            .with_label(label::KIND, "fake");
        for capability in &self.config.capabilities {
            declaration = declaration.with_capability(*capability);
        }
        for (capability, priority) in &self.config.priorities {
            declaration = declaration.with_priority(*capability, *priority);
        }
        // 拼音与语音同时声明时共用一个引擎;只声明一项时互斥没有意义,不声明。
        let both = Capability::ALL.iter().all(|c| self.config.declares(*c));
        declaration
            .with_feature_if(both, feature::EXCLUSIVE)
            .with_feature_if(self.config.speech.level, feature::SPEECH_LEVEL)
            .with_feature_if(self.config.supports_vocabulary, feature::VOCABULARY)
            .with_feature_if(self.config.candidate_depth_pages > 0, feature::CANDIDATE_DEPTH)
            .with_feature_if(self.config.resource_usage.is_some(), feature::RESOURCE_USAGE)
            .with_feature_if(self.config.self_learning, feature::SELF_LEARNING)
            .with_feature_if(self.config.key_batch, feature::KEY_BATCH)
    }

    /// 声明了批量按键并处理 `more_keys`。
    pub fn key_batch(&self) -> bool {
        self.config.key_batch
    }

    /// 记一次批量按键请求。
    pub fn note_batch(&self) {
        self.lock().batch_calls += 1;
    }

    /// 整表替换词表,返回采用的条数(假后端全部采用)。没有声明词表能力时不保存,返回 `None`;
    /// 调用次数照样计数,所以测试能发现"没有声明却被调用"。
    pub fn set_vocabulary(&self, phrases: Vec<String>) -> Option<u32> {
        let mut state = self.lock();
        state.vocabulary_calls += 1;
        if !self.config.supports_vocabulary {
            return None;
        }
        state.vocabulary = phrases;
        Some(state.vocabulary.len() as u32)
    }

    /// 最近一次收到的词表,和 SetVocabulary 被调用的次数(包括被拒绝的,测试用)。
    pub fn vocabulary(&self) -> (Vec<String>, u32) {
        let state = self.lock();
        (state.vocabulary.clone(), state.vocabulary_calls)
    }

    /// 拼音调用的统计(测试用)。
    pub fn pinyin_stats(&self) -> PinyinStats {
        let state = self.lock();
        PinyinStats {
            keys: state.key_calls,
            resets: state.reset_calls,
            batches: state.batch_calls,
            composing: state
                .pinyin
                .as_ref()
                .map(|c| (c.session_id.clone(), c.buffer.clone())),
        }
    }

    pub fn health(&self) -> GetHealthResponse {
        // 引擎不可用时健康状态也报告不可用,两处保持一致。
        if self.config.faults.engine_unavailable {
            return GetHealthResponse {
                state: PbHealthState::Unavailable as i32,
                reason: HealthReason::Failed as i32,
                detail: "注入的故障:引擎不可用".to_string(),
                resources: None,
            };
        }
        let (state, reason) = match self.config.health.state {
            HealthState::Ready => (PbHealthState::Ready, HealthReason::None),
            HealthState::Degraded => (PbHealthState::Degraded, HealthReason::SlowResponse),
            HealthState::Unavailable => (PbHealthState::Unavailable, HealthReason::Failed),
        };
        GetHealthResponse {
            state: state as i32,
            reason: reason as i32,
            detail: self.config.health.detail.clone(),
            resources: self.resource_usage(),
        }
    }

    fn resource_usage(&self) -> Option<ResourceUsage> {
        let fake = self.config.resource_usage.as_ref()?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        Some(ResourceUsage {
            sampled_at_unix_ms: now_ms,
            // 每个墙钟毫秒用 500 微秒 CPU:50%。
            cpu_usage_usec: now_ms.saturating_mul(500),
            memory_bytes: fake.memory_bytes,
            memory_limit_bytes: fake.memory_limit_bytes,
            pids: fake.pids,
            disk_bytes: fake.disk_bytes,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // 持锁期间不会 panic,中毒时仍取出状态,避免一次 panic 拖垮整个假引擎。
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn available(&self) -> Result<(), Rejection> {
        if self.config.faults.engine_unavailable {
            return Err(Rejection::new(
                ErrorCode::EngineUnavailable,
                "引擎不可用(注入的故障)",
            ));
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // 拼音
    // -----------------------------------------------------------------------

    /// 按键。字母追加到组合;退格删除最后一个字母;Esc 清空组合。
    /// 空格、数字键和翻页键交还前端,由 PinyinSelect 或 Gateway 处理(见 README)。
    pub fn pinyin_key(
        &self,
        session_id: &str,
        key: Option<&KeyEvent>,
        page_size: u32,
    ) -> Result<PinyinResult, Rejection> {
        self.available()?;
        require_session(session_id)?;
        let key = key.ok_or(Rejection::new(ErrorCode::InvalidRequest, "缺少按键"))?;
        if !(1..=254).contains(&key.virtual_key) {
            return Err(Rejection::new(
                ErrorCode::InvalidKey,
                "virtual_key 不在 1 到 254",
            ));
        }
        let page_size = match page_size {
            0 => DEFAULT_PAGE_SIZE,
            1..=9 => page_size,
            _ => {
                return Err(Rejection::new(
                    ErrorCode::InvalidRequest,
                    "候选页大小须在 0 到 9 之间",
                ))
            }
        };

        let mut st = self.lock();
        st.key_calls += 1;
        if let Some(speech) = &st.speech {
            return Err(if speech.session_id == session_id {
                Rejection::new(
                    ErrorCode::SessionSpeechInProgress,
                    "同一会话的语音尚未结束,拼音请求被拒绝",
                )
            } else {
                Rejection::new(ErrorCode::EngineHeldBySpeech, "引擎正被语音会话占用")
            });
        }
        if let Some(comp) = &st.pinyin {
            if comp.session_id != session_id {
                return Err(Rejection::new(
                    ErrorCode::EngineHeldByPinyin,
                    "引擎正被另一个拼音会话占用",
                ));
            }
        }

        let modifiers = key.modifiers.unwrap_or_default();
        if modifiers.control || modifiers.alt || modifiers.meta {
            return Ok(unhandled());
        }

        let State {
            next_snapshot,
            pinyin,
            ..
        } = &mut *st;
        match key.virtual_key {
            // 字母 A 到 Z:追加小写字母。
            0x41..=0x5A => {
                let letter = (key.virtual_key as u8 + 0x20) as char;
                let comp = pinyin.get_or_insert_with(|| Composition {
                    session_id: session_id.to_string(),
                    buffer: String::new(),
                    apostrophes: self.config.apostrophe_preedit,
                    snapshot: 0,
                    candidates: Vec::new(),
                    page_size,
                    first_page_only: self.config.candidate_depth_pages > 0,
                });
                comp.page_size = page_size;
                comp.buffer.push(letter);
                refresh(next_snapshot, comp, &self.config.pinyin_lexicon);
                Ok(composing(comp))
            }
            // 退格:删除最后一个字母;删空后组合结束,不提交文本。
            0x08 => {
                let Some(comp) = pinyin.as_mut() else {
                    return Ok(unhandled());
                };
                comp.buffer.pop();
                if comp.buffer.is_empty() {
                    pinyin.take();
                    return Ok(cancelled());
                }
                refresh(next_snapshot, comp, &self.config.pinyin_lexicon);
                Ok(composing(comp))
            }
            // Esc:清空组合,不提交文本。
            0x1B => match pinyin.take() {
                None => Ok(unhandled()),
                Some(_) => Ok(cancelled()),
            },
            // 其余按键(空格、数字 1 到 9、PgUp、PgDn 等)交还前端。
            _ => Ok(unhandled()),
        }
    }

    /// 选词。index 是快照 texts 里的下标(从 0 开始),与页无关。
    pub fn pinyin_select(
        &self,
        session_id: &str,
        snapshot: u64,
        index: u32,
        select_key: i32,
    ) -> Result<PinyinResult, Rejection> {
        self.available()?;
        require_session(session_id)?;
        if select_key != SelectKey::Space as i32 && select_key != SelectKey::Digit as i32 {
            return Err(Rejection::new(
                ErrorCode::InvalidRequest,
                "select_key 未设置或取值无效",
            ));
        }

        let mut st = self.lock();
        let State {
            next_snapshot,
            pinyin,
            ..
        } = &mut *st;
        let comp = match pinyin.as_ref() {
            Some(c) if c.session_id == session_id => c,
            _ => {
                return Err(Rejection::new(
                    ErrorCode::StaleSnapshot,
                    "快照不属于该会话,或组合已结束",
                ))
            }
        };
        if comp.snapshot != snapshot {
            return Err(Rejection::new(
                ErrorCode::StaleSnapshot,
                "快照已被替换",
            ));
        }
        let candidate = comp
            .candidates
            .get(index as usize)
            .cloned()
            .ok_or(Rejection::new(
                ErrorCode::InvalidCandidate,
                "index 超出候选范围",
            ))?;

        // 上屏 candidate.consumed 字节,剩余拼音留在预编辑。
        let comp = pinyin.take().expect("上面已确认组合存在");
        let remaining = comp.buffer[candidate.consumed..].to_string();
        if remaining.is_empty() {
            return Ok(PinyinResult {
                code: PinyinCode::Committed as i32,
                commit_text: candidate.text.clone(),
                preedit: String::new(),
                cursor: 0,
                candidates: None,
            });
        }
        let mut rest = Composition {
            session_id: comp.session_id,
            buffer: remaining,
            apostrophes: comp.apostrophes,
            snapshot: 0,
            candidates: Vec::new(),
            page_size: comp.page_size,
            first_page_only: comp.first_page_only,
        };
        refresh(next_snapshot, &mut rest, &self.config.pinyin_lexicon);
        let result = PinyinResult {
            code: PinyinCode::Committed as i32,
            commit_text: candidate.text.clone(),
            preedit: display(&rest),
            cursor: display(&rest).len() as u32,
            candidates: Some(candidate_list(&rest)),
        };
        *pinyin = Some(rest);
        Ok(result)
    }

    pub fn supports_candidate_depth(&self) -> bool {
        self.config.candidate_depth_pages > 0
    }

    /// 读深(决策 0018):只读。快照必须是当前的;返回前 `pages` 页(不超过声明的上限)。
    pub fn pinyin_candidates(
        &self,
        session_id: &str,
        snapshot: u64,
        pages: u32,
    ) -> Result<CandidateList, Rejection> {
        self.available()?;
        require_session(session_id)?;
        let st = self.lock();
        let comp = match st.pinyin.as_ref() {
            Some(c) if c.session_id == session_id && c.snapshot == snapshot => c,
            _ => {
                return Err(Rejection::new(
                    ErrorCode::StaleSnapshot,
                    "快照不属于该会话、已被替换,或组合已结束",
                ))
            }
        };
        let cap = self.config.candidate_depth_pages;
        let pages = if pages == 0 { cap } else { pages.min(cap) };
        Ok(candidate_list_of(comp, pages as usize * comp.page_size as usize))
    }

    /// 重置:清空该会话的组合,候选快照随之失效。其他会话的组合不受影响。
    pub fn pinyin_reset(&self, session_id: &str) -> Result<(), Rejection> {
        self.available()?;
        require_session(session_id)?;
        let mut st = self.lock();
        st.reset_calls += 1;
        if matches!(&st.pinyin, Some(c) if c.session_id == session_id) {
            st.pinyin = None;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // 语音
    // -----------------------------------------------------------------------

    pub fn speech_press(&self, session_id: &str) -> Result<(), Rejection> {
        self.available()?;
        require_session(session_id)?;
        let mut st = self.lock();
        match &st.speech {
            Some(s) if s.session_id == session_id => {
                return Err(Rejection::new(
                    ErrorCode::InvalidRequest,
                    "语音会话已在进行中",
                ))
            }
            Some(_) => {
                return Err(Rejection::new(
                    ErrorCode::EngineHeldBySpeech,
                    "引擎正被另一个语音会话占用",
                ))
            }
            None => {}
        }
        match &st.pinyin {
            Some(c) if c.session_id != session_id => {
                return Err(Rejection::new(
                    ErrorCode::EngineHeldByPinyin,
                    "引擎正被拼音会话占用",
                ))
            }
            // 同一会话的拼音组合被清空,然后开始录音。
            Some(_) => st.pinyin = None,
            None => {}
        }
        st.speech = Some(Speech {
            session_id: session_id.to_string(),
            phase: Phase::Recording,
            level_calls: 0,
        });
        Ok(())
    }

    pub fn speech_release(&self, session_id: &str) -> Result<(), Rejection> {
        self.available()?;
        require_session(session_id)?;
        let mut st = self.lock();
        let speech = speech_for(&mut st, session_id)?;
        match speech.phase {
            Phase::Recording => {
                speech.phase = Phase::Awaiting { polls: 0 };
                Ok(())
            }
            _ => Err(Rejection::new(
                ErrorCode::InvalidRequest,
                "语音会话已松开",
            )),
        }
    }

    /// 输入电平:只在录音中(已按下、尚未松开)有,按调用次数循环 0.2、0.4、0.6、0.8。
    pub fn speech_level(&self, session_id: &str) -> Result<f32, Rejection> {
        self.available()?;
        require_session(session_id)?;
        let mut st = self.lock();
        let speech = speech_for(&mut st, session_id)?;
        if !matches!(speech.phase, Phase::Recording) {
            return Err(Rejection::new(
                ErrorCode::UnknownSession,
                "语音会话不存在,或属于别的会话",
            ));
        }
        let level = 0.2 * ((speech.level_calls % 4) + 1) as f32;
        speech.level_calls += 1;
        Ok(level)
    }

    pub fn speech_poll(&self, session_id: &str) -> Result<SpeechPollResult, Rejection> {
        self.available()?;
        require_session(session_id)?;
        let cfg = &self.config.speech;
        let mut st = self.lock();
        let speech = speech_for(&mut st, session_id)?;

        let step = match &mut speech.phase {
            Phase::Recording => SpeechStep::Pending,
            Phase::Final => SpeechStep::Final,
            Phase::Awaiting { polls } => {
                let seen = *polls;
                if seen < cfg.pending_polls {
                    *polls += 1;
                    SpeechStep::Pending
                } else if cfg.no_speech {
                    SpeechStep::NoSpeech
                } else {
                    let draft_index = seen - cfg.pending_polls;
                    if draft_index < cfg.draft_count {
                        *polls += 1;
                        SpeechStep::Draft(draft_prefix(
                            &cfg.final_text,
                            draft_index + 1,
                            cfg.draft_count + 1,
                        ))
                    } else {
                        SpeechStep::Final
                    }
                }
            }
        };

        match step {
            SpeechStep::Pending => Ok(speech_result(SpeechState::Pending(SpeechPending {}))),
            SpeechStep::Draft(text) => {
                Ok(speech_result(SpeechState::Draft(SpeechDraft { text })))
            }
            SpeechStep::Final => {
                speech.phase = Phase::Final;
                Ok(speech_result(SpeechState::FinalResult(SpeechFinal {
                    text: cfg.final_text.clone(),
                })))
            }
            SpeechStep::NoSpeech => {
                // 无语音:会话在这次轮询后结束。
                st.speech = None;
                Ok(speech_result(SpeechState::NoSpeech(SpeechNoSpeech {})))
            }
        }
    }

    pub fn speech_ack(&self, session_id: &str) -> Result<(), Rejection> {
        self.available()?;
        require_session(session_id)?;
        let mut st = self.lock();
        let speech = speech_for(&mut st, session_id)?;
        match speech.phase {
            Phase::Final => {
                st.speech = None;
                Ok(())
            }
            _ => Err(Rejection::new(
                ErrorCode::FinalNotReady,
                "尚无最终结果,或还未松键",
            )),
        }
    }

    pub fn speech_cancel(&self, session_id: &str) -> Result<(), Rejection> {
        self.available()?;
        require_session(session_id)?;
        let mut st = self.lock();
        speech_for(&mut st, session_id)?;
        st.speech = None;
        Ok(())
    }
}

fn require_session(session_id: &str) -> Result<(), Rejection> {
    if session_id.is_empty() {
        return Err(Rejection::new(
            ErrorCode::InvalidRequest,
            "session_id 不能为空",
        ));
    }
    Ok(())
}

/// 取出属于该会话的语音会话;不存在或属于别的会话时返回 UNKNOWN_SESSION。
fn speech_for<'a>(st: &'a mut State, session_id: &str) -> Result<&'a mut Speech, Rejection> {
    match st.speech.as_mut() {
        Some(s) if s.session_id == session_id => Ok(s),
        _ => Err(Rejection::new(
            ErrorCode::UnknownSession,
            "语音会话不存在,或属于别的会话",
        )),
    }
}

/// 第 `k` 个草稿:最终文字的前 `n * k / total` 个字(至少 1 个字)。
fn draft_prefix(final_text: &str, k: u32, total: u32) -> String {
    let chars: Vec<char> = final_text.chars().collect();
    let n = chars.len();
    let len = (n * k as usize / total as usize).clamp(1, n);
    chars[..len].iter().collect()
}

fn speech_result(state: SpeechState) -> SpeechPollResult {
    SpeechPollResult { state: Some(state) }
}

/// 重新生成候选并分配新快照号。快照号全局递增,旧快照随之失效。
fn refresh(next_snapshot: &mut u64, comp: &mut Composition, extra: &[Extra]) {
    comp.candidates = candidates_with(&comp.buffer, extra);
    comp.snapshot = *next_snapshot;
    *next_snapshot += 1;
}

/// 预编辑的显示:输入的字母,或(`apostrophe_preedit`)用撇号分音节的写法。
fn display(comp: &Composition) -> String {
    if comp.apostrophes {
        syllables(&comp.buffer).join("'")
    } else {
        comp.buffer.clone()
    }
}

/// 消耗了 `letters` 个字母时,在显示的预编辑里从开头数过去的字节数。
/// 带撇号时算到被消耗的最后一个音节之后的撇号为止(整段时没有撇号可算);音节被切在中间时算到那个字母。
fn display_len(comp: &Composition, letters: usize) -> usize {
    if !comp.apostrophes {
        return letters;
    }
    let shown = display(comp);
    let mut seen = 0;
    for (at, c) in shown.char_indices() {
        if c != '\'' {
            seen += 1;
        }
        if seen == letters {
            let end = at + c.len_utf8();
            return if shown[end..].starts_with('\'') { end + 1 } else { end };
        }
    }
    shown.len()
}

fn candidate_list(comp: &Composition) -> CandidateList {
    let limit = if comp.first_page_only {
        comp.page_size as usize
    } else {
        usize::MAX
    };
    candidate_list_of(comp, limit)
}

/// 前 `limit` 个候选。
fn candidate_list_of(comp: &Composition, limit: usize) -> CandidateList {
    CandidateList {
        snapshot: comp.snapshot,
        texts: comp.candidates.iter().take(limit).map(|c| c.text.clone()).collect(),
        page_size: comp.page_size,
        // 假后端总是给出消耗长度:词条整段匹配时是整段预编辑,前缀匹配时是前缀长度。
        consumed_lens: comp
            .candidates
            .iter()
            .take(limit)
            .map(|c| display_len(comp, c.consumed) as u32)
            .collect(),
    }
}

fn composing(comp: &Composition) -> PinyinResult {
    PinyinResult {
        code: PinyinCode::Composing as i32,
        commit_text: String::new(),
        preedit: display(comp),
        cursor: display(comp).len() as u32,
        candidates: Some(candidate_list(comp)),
    }
}

fn cancelled() -> PinyinResult {
    PinyinResult {
        code: PinyinCode::Cancelled as i32,
        ..Default::default()
    }
}

fn unhandled() -> PinyinResult {
    PinyinResult {
        code: PinyinCode::Unhandled as i32,
        ..Default::default()
    }
}
