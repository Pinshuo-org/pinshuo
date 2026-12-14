//! 协议层的会话状态:`session_id` 到输入法会话的映射、候选快照,以及把输入法的状态翻译成协议里的结果码。
//!
//! 与其他后端的差别(都在这里声明,并有测试):
//! - 不互斥(不声明 exclusive 特性):输入法会话彼此独立,多个 `session_id` 可以同时组合。
//! - 部分选词按协议当场上屏。librime 自己把已选的候选留在组合里(预编辑变成"已选文字加剩余拼音",退格可以撤销),
//!   这里把已选的文字取出来作为 `commit_text`,把剩余拼音重放进一个干净的组合,所以 `PinyinSelect` 返回
//!   COMMITTED 加剩余的预编辑和新候选,与协议、与其他后端一致(多拼音后端的 Gateway 也依赖这一点,见决策 0009)。
//!   代价:剩余拼音的候选不再带着已选文字的上下文(librime 的句子级联想在部分选词之后失效),退格不能撤销选词。
//! - 预编辑只有拼音字母和撇号:librime 自己在音节之间加的空格换成撇号(`ni hao` 写成 `ni'hao`),与豆包后端的写法一致,
//!   Gateway 只按字母比较,并只重放字母和撇号。`cursor` 是 UTF-8 字节偏移。
//! - 候选快照号全局递增。每次返回候选都换新快照,旧快照随之失效。
//!
//! 隐私:拼音、预编辑、候选和上屏文字不写入日志,错误说明也只用固定文字。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pinshuo_proto::engine::{
    CandidateList, EngineError, ErrorCode, GetCapabilitiesResponse, GetHealthResponse,
    HealthReason, HealthState, KeyEvent, PinyinCode, PinyinResult, SelectKey,
};
use pinshuo_proto::{feature, label, Capability};

/// 拼音的优先级(`param.pinshuo.dev/*-priority`):数字越小越优先。Gateway 自动登记时按它排引擎列表(决策 0029)。
/// 全部后端的排位:拼音 doubao 10、wanxiang 20、sogou 30、xunfei 40、qqpinyin 50、baidu 60、wetype 70;
/// 语音:联网识别的在前(doubao 10、sogou 20、azure 30、xunfei 40),本地模型在后(sensevoice 50、funasr 60、qwen 70)。间隔留出,中间可以插新后端。
/// 同一份程序可以跑多个 Rime 方案实例(万象、雾凇、白霜……),各实例用 `--pinyin-priority` 给出自己的排位,这是默认值(万象)。
pub const DEFAULT_PINYIN_PRIORITY: u32 = 20;

use crate::ime::{Ime, ImeContext};
use crate::keymap;

/// 候选页大小的默认值(协议:0 表示默认 5)。
pub const DEFAULT_PAGE_SIZE: u32 = 5;
/// 同时保留的输入法会话上限。超过时先淘汰没有在组合的。
const MAX_SESSIONS: usize = 32;

/// 一次业务拒绝:错误码加固定的说明文字。说明文字不含用户输入。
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

#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// 读深最多读几页(决策 0018);0 表示不声明读深能力,按键返回全部候选。
    /// 大于 0 时按键和选词只返回第一页,更深的候选经 `pinyin_candidates` 读(进程内的 librime,读深只是多取几项)。
    pub candidate_depth_pages: u32,
    /// 引擎标识,写在能力声明里,例如 `wanxiang`。
    pub engine_id: String,
    /// 拼音优先级,写在能力声明的 `param.pinshuo.dev/pinyin-priority`,数字越小越优先(决策 0029)。
    pub pinyin_priority: u32,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            candidate_depth_pages: 0,
            engine_id: "wanxiang".to_string(),
            pinyin_priority: DEFAULT_PINYIN_PRIORITY,
        }
    }
}

/// 后端的健康状态。`detail` 是给人看的固定说明,不含用户输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    /// 正在启动(初始化、部署方案)。
    Starting,
    Ready,
    /// 启动失败。
    Failed(String),
    /// 缺依赖:没有 librime,或找不到万象方案文件。
    DependencyMissing(String),
}

struct Sess {
    ime_id: u64,
    /// 最近一次返回给调用方的候选快照号。0 表示没有有效快照。
    snapshot: u64,
    /// 那份快照里的候选个数。
    candidates: usize,
    composing: bool,
    /// 最近一次返回给调用方的预编辑(原样)、候选和页大小:读深时核对「同一张表、只在后面追加」。
    /// `candidates` 仍是引擎里的全表个数,选词的下标按全表算。
    preedit: String,
    sent: Vec<String>,
    page_size: u32,
}

struct State {
    sessions: HashMap<String, Sess>,
}

pub struct Engine {
    config: EngineConfig,
    ime: Mutex<Option<Arc<dyn Ime>>>,
    health: Mutex<Health>,
    /// 输入法软件的信息,挂上输入法时读一次。
    software: Mutex<crate::software::SoftwareInfo>,
    state: Mutex<State>,
    next_snapshot: AtomicU64,
    /// 读本容器的资源占用,填进健康检查(决策 0026)。
    resources: pinshuo_resources::ResourceReader,
}

impl Engine {
    /// 新建引擎。输入法还没挂上,健康状态是启动中,拼音请求返回 ENGINE_UNAVAILABLE。
    pub fn new(config: EngineConfig) -> Self {
        Self {
            config,
            ime: Mutex::new(None),
            health: Mutex::new(Health::Starting),
            software: Mutex::new(crate::software::SoftwareInfo::default()),
            state: Mutex::new(State {
                sessions: HashMap::new(),
            }),
            next_snapshot: AtomicU64::new(1),
            resources: pinshuo_resources::ResourceReader::from_env(),
        }
    }

    /// 挂上已经启动好的输入法,状态变为就绪。
    pub fn attach(&self, ime: Arc<dyn Ime>) {
        *lock(&self.software) = ime.software_info();
        *lock(&self.ime) = Some(ime);
        *lock(&self.health) = Health::Ready;
    }

    pub fn set_health(&self, health: Health) {
        *lock(&self.health) = health;
    }

    pub fn health_state(&self) -> Health {
        lock(&self.health).clone()
    }

    pub fn capabilities(&self) -> GetCapabilitiesResponse {
        let caps = GetCapabilitiesResponse::new(self.config.engine_id.clone())
            .with_engine_version(env!("CARGO_PKG_VERSION"))
            .with_label(label::KIND, "ime")
            .with_capability(Capability::Pinyin)
            .with_priority(Capability::Pinyin, self.config.pinyin_priority)
            .with_feature_if(self.config.candidate_depth_pages > 0, feature::CANDIDATE_DEPTH)
            .with_feature(feature::RESOURCE_USAGE);
        // 输入法软件的版本:输入法还没挂上(启动中)时没有,挂上后下一次读声明就有。
        lock(&self.software).apply(caps)
    }

    pub fn health(&self) -> GetHealthResponse {
        let (state, reason, detail) = match self.health_state() {
            Health::Starting => (
                HealthState::Unavailable,
                HealthReason::Starting,
                "万象方案正在部署".to_string(),
            ),
            Health::Ready => (HealthState::Ready, HealthReason::None, String::new()),
            Health::Failed(detail) => (HealthState::Unavailable, HealthReason::Failed, detail),
            Health::DependencyMissing(detail) => (
                HealthState::Unavailable,
                HealthReason::DependencyMissing,
                detail,
            ),
        };
        GetHealthResponse {
            state: state as i32,
            reason: reason as i32,
            detail,
            resources: Some(self.resources.read()),
        }
    }

    /// 就绪才返回输入法;否则 ENGINE_UNAVAILABLE。
    fn ready(&self) -> Result<Arc<dyn Ime>, Rejection> {
        if self.health_state() != Health::Ready {
            return Err(Rejection::new(
                ErrorCode::EngineUnavailable,
                "万象引擎未就绪",
            ));
        }
        lock(&self.ime)
            .clone()
            .ok_or(Rejection::new(ErrorCode::EngineUnavailable, "万象引擎未就绪"))
    }

    // -----------------------------------------------------------------------
    // 拼音
    // -----------------------------------------------------------------------

    /// 按键。没有组合时只有字母能开始一段组合,其余键交还前端。
    pub fn pinyin_key(
        &self,
        session_id: &str,
        key: Option<&KeyEvent>,
        page_size: u32,
    ) -> Result<PinyinResult, Rejection> {
        let ime = self.ready()?;
        require_session(session_id)?;
        let key = key.ok_or(Rejection::new(ErrorCode::InvalidRequest, "缺少按键"))?;
        if !(1..=254).contains(&key.virtual_key) {
            return Err(Rejection::new(
                ErrorCode::InvalidKey,
                "virtual_key 不在 1 到 254",
            ));
        }
        let page_size = effective_page_size(page_size)?;

        let modifiers = key.modifiers.unwrap_or_default();
        if modifiers.control || modifiers.alt || modifiers.meta {
            return Ok(unhandled());
        }
        let Some((code, mask)) = keymap::rime_key(key.virtual_key, modifiers.shift) else {
            return Ok(unhandled());
        };

        let mut st = lock(&self.state);
        let was_composing = st.sessions.get(session_id).is_some_and(|s| s.composing);
        if !was_composing && !keymap::starts_composition(key.virtual_key) {
            return Ok(unhandled());
        }
        let ime_id = self.ensure_session(&mut st, ime.as_ref(), session_id)?;

        let handled = ime.process_key(ime_id, code, mask);
        let commit = ime.take_commit(ime_id);
        let context = ime.context(ime_id).filter(|c| c.composing);
        let sess = st.sessions.get_mut(session_id).expect("会话刚确认过存在");
        Ok(self.outcome(sess, was_composing, handled, commit, context, page_size))
    }

    /// 选词。`index` 是快照里的下标(从 0 开始),与页无关。
    pub fn pinyin_select(
        &self,
        session_id: &str,
        snapshot: u64,
        index: u32,
        select_key: i32,
    ) -> Result<PinyinResult, Rejection> {
        let ime = self.ready()?;
        require_session(session_id)?;
        if select_key != SelectKey::Space as i32 && select_key != SelectKey::Digit as i32 {
            return Err(Rejection::new(
                ErrorCode::InvalidRequest,
                "select_key 未设置或取值无效",
            ));
        }

        let mut st = lock(&self.state);
        let sess = match st.sessions.get_mut(session_id) {
            Some(s) if s.composing && s.snapshot != 0 => s,
            _ => {
                return Err(Rejection::new(
                    ErrorCode::StaleSnapshot,
                    "快照不属于该会话,或组合已结束",
                ))
            }
        };
        if sess.snapshot != snapshot {
            return Err(Rejection::new(ErrorCode::StaleSnapshot, "快照已被替换"));
        }
        if index as usize >= sess.candidates {
            return Err(Rejection::new(
                ErrorCode::InvalidCandidate,
                "index 超出候选范围",
            ));
        }
        if !ime.select(sess.ime_id, index as usize) {
            return Err(Rejection::new(
                ErrorCode::InvalidCandidate,
                "引擎不接受这个候选",
            ));
        }
        let mut commit = ime.take_commit(sess.ime_id);
        let mut context = ime.context(sess.ime_id).filter(|c| c.composing);
        // librime 的部分选词不上屏,已选的文字留在预编辑开头。取出来当场上屏,剩余拼音重放进干净的组合。
        if commit.is_none() {
            if let Some(ctx) = context.as_ref().filter(|c| c.sel_start > 0) {
                let (confirmed, rest) = split_confirmed(ctx);
                ime.clear(sess.ime_id);
                for ch in rest.chars() {
                    ime.process_key(sess.ime_id, ch as u32, 0);
                }
                // 重放不应产生上屏;若有,丢掉,以免下次误当作这次的结果。
                let _ = ime.take_commit(sess.ime_id);
                commit = Some(confirmed);
                context = ime.context(sess.ime_id).filter(|c| c.composing);
            }
        }
        Ok(self.outcome(sess, true, true, commit, context, DEFAULT_PAGE_SIZE))
    }

    pub fn supports_candidate_depth(&self) -> bool {
        self.config.candidate_depth_pages > 0
    }

    /// 读深(决策 0018):只读。快照必须是该会话当前的;librime 的候选表没有变(预编辑一致、此前返回的是它的前缀),
    /// 才返回前 `pages` 页(不超过 `candidate_depth_pages`),否则当作组合已变化,返回 STALE_SNAPSHOT。
    pub fn pinyin_candidates(
        &self,
        session_id: &str,
        snapshot: u64,
        pages: u32,
    ) -> Result<CandidateList, Rejection> {
        let ime = self.ready()?;
        require_session(session_id)?;
        let stale = Rejection::new(
            ErrorCode::StaleSnapshot,
            "快照不属于该会话、已被替换,或组合已结束",
        );
        let mut st = lock(&self.state);
        let Some(sess) = st
            .sessions
            .get_mut(session_id)
            .filter(|s| s.composing && s.snapshot != 0 && s.snapshot == snapshot)
        else {
            return Err(stale);
        };
        let Some(ctx) = ime.context(sess.ime_id).filter(|c| c.composing) else {
            return Err(stale);
        };
        if ctx.preedit != sess.preedit || !ctx.candidates.starts_with(&sess.sent) {
            return Err(stale);
        }
        let cap = self.config.candidate_depth_pages.max(1);
        let pages = if pages == 0 { cap } else { pages.min(cap) };
        // 不比已经返回的更少:前面的部分必须与此前完全一致。
        let take = (pages as usize * sess.page_size as usize).max(sess.sent.len());
        let texts: Vec<String> = ctx.candidates.into_iter().take(take).collect();
        sess.sent = texts.clone();
        Ok(CandidateList {
            snapshot,
            texts,
            page_size: sess.page_size,
            consumed_lens: Vec::new(),
        })
    }

    /// 重置:清空该会话的组合,候选快照随之失效。其他会话不受影响。
    pub fn pinyin_reset(&self, session_id: &str) -> Result<(), Rejection> {
        require_session(session_id)?;
        let mut st = lock(&self.state);
        let Some(sess) = st.sessions.get_mut(session_id) else {
            return Ok(());
        };
        if let Some(ime) = lock(&self.ime).clone() {
            ime.clear(sess.ime_id);
        }
        sess.composing = false;
        sess.snapshot = 0;
        sess.candidates = 0;
        Ok(())
    }

    /// 取出(或新建)该 `session_id` 的输入法会话。会话太多时先淘汰没有在组合的。
    fn ensure_session(
        &self,
        st: &mut MutexGuard<'_, State>,
        ime: &dyn Ime,
        session_id: &str,
    ) -> Result<u64, Rejection> {
        if let Some(s) = st.sessions.get(session_id) {
            return Ok(s.ime_id);
        }
        if st.sessions.len() >= MAX_SESSIONS {
            let idle: Vec<String> = st
                .sessions
                .iter()
                .filter(|(_, s)| !s.composing)
                .map(|(k, _)| k.clone())
                .collect();
            for key in idle {
                if let Some(s) = st.sessions.remove(&key) {
                    ime.destroy_session(s.ime_id);
                }
            }
        }
        let ime_id = ime.create_session().ok_or(Rejection::new(
            ErrorCode::EngineUnavailable,
            "无法创建输入法会话",
        ))?;
        st.sessions.insert(
            session_id.to_string(),
            Sess {
                ime_id,
                snapshot: 0,
                candidates: 0,
                composing: false,
                preedit: String::new(),
                sent: Vec::new(),
                page_size: DEFAULT_PAGE_SIZE,
            },
        );
        Ok(ime_id)
    }

    /// 把一次按键或选词之后的输入法状态翻译成协议结果,并更新会话记录。
    fn outcome(
        &self,
        sess: &mut Sess,
        was_composing: bool,
        handled: bool,
        commit: Option<String>,
        context: Option<ImeContext>,
        page_size: u32,
    ) -> PinyinResult {
        match (commit, context) {
            // 有上屏文字。若组合还在(上屏之后还有剩余),带上剩余的预编辑和新候选。
            (Some(text), context) => {
                sess.composing = context.is_some();
                let mut result = match context {
                    Some(ctx) => self.composing_result(sess, ctx, page_size),
                    None => {
                        sess.snapshot = 0;
                        sess.candidates = 0;
                        PinyinResult::default()
                    }
                };
                result.code = PinyinCode::Committed as i32;
                result.commit_text = text;
                result
            }
            // 组合还在。引擎没处理这个键且组合本来就在:交还前端,组合和快照都不变。
            (None, Some(ctx)) => {
                if !handled && was_composing {
                    return unhandled();
                }
                sess.composing = true;
                self.composing_result(sess, ctx, page_size)
            }
            // 组合没了,也没有上屏文字:取消(退格删空、Esc)。本来就没有组合则是没处理。
            (None, None) => {
                sess.composing = false;
                sess.snapshot = 0;
                sess.candidates = 0;
                if was_composing {
                    PinyinResult {
                        code: PinyinCode::Cancelled as i32,
                        ..Default::default()
                    }
                } else {
                    unhandled()
                }
            }
        }
    }

    /// 组合中的结果:分配新快照,记下候选个数。
    fn composing_result(&self, sess: &mut Sess, ctx: ImeContext, page_size: u32) -> PinyinResult {
        let snapshot = self.next_snapshot.fetch_add(1, Ordering::SeqCst);
        sess.snapshot = snapshot;
        sess.candidates = ctx.candidates.len();
        // 开了读深:只带第一页,更深的由 `pinyin_candidates` 读。没开:带全表。
        let texts: Vec<String> = if self.config.candidate_depth_pages > 0 {
            ctx.candidates.iter().take(page_size as usize).cloned().collect()
        } else {
            ctx.candidates
        };
        sess.preedit = ctx.preedit.clone();
        sess.sent = texts.clone();
        sess.page_size = page_size;
        PinyinResult {
            code: PinyinCode::Composing as i32,
            commit_text: String::new(),
            // librime 在音节之间加空格;协议里的预编辑只有字母和撇号,所以换成撇号(同样一个字节,光标不变)。
            preedit: ctx.preedit.replace(' ', "'"),
            cursor: ctx.cursor,
            candidates: Some(CandidateList {
                snapshot,
                texts,
                page_size,
                // 留空 = 每个候选都消耗整段预编辑(协议约定)。部分选词时万象自己把剩余拼音重放,
                // 不需要 Gateway 帮它对齐。
                consumed_lens: Vec::new(),
            }),
        }
    }
}

/// 把部分选词之后的预编辑拆成"已选的文字"和"剩余拼音"(只留字母和撇号,librime 加的空格丢掉)。
fn split_confirmed(ctx: &ImeContext) -> (String, String) {
    let mut at = (ctx.sel_start as usize).min(ctx.preedit.len());
    // 偏移落在字符中间时往前退到边界,不会把汉字切坏。
    while !ctx.preedit.is_char_boundary(at) {
        at -= 1;
    }
    let (confirmed, rest) = ctx.preedit.split_at(at);
    let rest: String = rest
        .chars()
        .filter(|c| c.is_ascii_alphabetic() || *c == '\'')
        .collect();
    (confirmed.to_string(), rest)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // 持锁期间不会 panic;中毒时仍取出状态,避免一次 panic 拖垮整个后端。
    m.lock().unwrap_or_else(|e| e.into_inner())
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

fn effective_page_size(requested: u32) -> Result<u32, Rejection> {
    match requested {
        0 => Ok(DEFAULT_PAGE_SIZE),
        1..=9 => Ok(requested),
        _ => Err(Rejection::new(
            ErrorCode::InvalidRequest,
            "候选页大小须在 0 到 9 之间",
        )),
    }
}

fn unhandled() -> PinyinResult {
    PinyinResult {
        code: PinyinCode::Unhandled as i32,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(preedit: &str, sel_start: u32) -> ImeContext {
        ImeContext {
            preedit: preedit.to_string(),
            cursor: preedit.len() as u32,
            sel_start,
            page_size: 5,
            composing: true,
            candidates: vec!["x".to_string()],
        }
    }

    #[test]
    fn split_confirmed_separates_chosen_text_from_remaining_pinyin() {
        let (done, rest) = split_confirmed(&ctx("拟好ma", 6));
        assert_eq!(done, "拟好");
        assert_eq!(rest, "ma");
    }

    #[test]
    fn split_confirmed_drops_the_spaces_librime_adds() {
        let (done, rest) = split_confirmed(&ctx("你hao ma", 3));
        assert_eq!(done, "你");
        assert_eq!(rest, "haoma");
    }

    #[test]
    fn split_confirmed_keeps_typed_apostrophes() {
        let (_, rest) = split_confirmed(&ctx("你xi'an", 3));
        assert_eq!(rest, "xi'an");
    }

    #[test]
    fn split_confirmed_never_cuts_inside_a_character() {
        // 偏移 4 落在第二个汉字中间(每个汉字 3 字节):往前退到边界。
        let (done, rest) = split_confirmed(&ctx("你好ma", 4));
        assert_eq!(done, "你");
        assert_eq!(rest, "ma", "落在汉字里的那部分汉字被丢掉,只留拼音");
    }

    #[test]
    fn declares_the_configured_engine_id_and_priority() {
        let default_caps = Engine::new(EngineConfig::default()).capabilities();
        assert_eq!(default_caps.engine_id, "wanxiang");
        assert_eq!(default_caps.priority(Capability::Pinyin), Some(DEFAULT_PINYIN_PRIORITY));

        let caps = Engine::new(EngineConfig {
            engine_id: "rime-ice".to_string(),
            pinyin_priority: 24,
            ..EngineConfig::default()
        })
        .capabilities();
        assert_eq!(caps.engine_id, "rime-ice");
        assert_eq!(caps.priority(Capability::Pinyin), Some(24), "各 Rime 方案实例用自己的排位");
    }

    #[test]
    fn composing_result_writes_syllable_separators_as_apostrophes() {
        let engine = Engine::new(EngineConfig::default());
        let mut sess = Sess {
            ime_id: 1,
            snapshot: 0,
            candidates: 0,
            composing: false,
            preedit: String::new(),
            sent: Vec::new(),
            page_size: DEFAULT_PAGE_SIZE,
        };
        let result = engine.composing_result(&mut sess, ctx("ni hao ma", 0), 5);
        assert_eq!(result.preedit, "ni'hao'ma");
        assert_eq!(result.cursor, 9, "替换前后字节数不变,光标不变");
    }
}
