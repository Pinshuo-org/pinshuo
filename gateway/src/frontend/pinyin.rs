//! 拼音会话:Gateway 保存的组合状态、候选分页与高亮,以及与拼音后端的调用和结果映射。
//!
//! 与 `protocol/client/client.proto` 的约定:
//! - 候选每页 [`PAGE_SIZE`](5)个,由 Gateway 决定,在 `CandidatePage.page_size` 里回显。引擎返回全表,分页在这里做。
//! - 候选状态(快照、全表、高亮)由 Gateway 保存,前端不接触引擎快照。选词用页内下标 `index_in_page`,
//!   Gateway 换算成全表下标后交给引擎的 `PinyinSelect`(连同快照)。
//! - 高亮:Gateway 记录全表下标。上下移动不循环;越过页末就翻到下一页(与 taijie 的 `CandidatePaging` 一致)。
//!   翻页(PgUp、PgDn 或 `PinyinPage`)把高亮移到新页的第一项。空格上屏高亮项。
//! - 数字 1 到 5 上屏当前页的第几项。该页没有对应候选时,数字被吞掉:组合不变,返回 COMPOSING
//!   (taijie 的行为)。数字 0、6 到 9 在组合中返回 UNHANDLED,交还应用(见下面的差别)。
//! - 空格、数字键、PgUp、PgDn、上、下只在组合中由 Gateway 处理,不发给引擎(与 doubao 后端的 D2 行为一致:
//!   引擎不接收空格、数字 1 到 9 和翻页键)。没有组合时它们返回 UNHANDLED,也不调用后端。
//! - Shift、Ctrl、Alt、Meta 任一按下:返回 UNHANDLED,组合不变(taijie 的行为:由应用处理)。
//! - 字母在没有组合时开始组合,转发给引擎。退格、Esc 和其他键在组合中转发给引擎;没有组合时返回 UNHANDLED。
//!
//! 与 taijie 的差别(均在此声明,并有测试):
//! - 数字 6 到 9 和 0:taijie 把它们作为普通按键处理;这里直接 UNHANDLED,不发给引擎。
//! - 候选规则(置顶、隐藏、降频)和统计不在本期范围,不实现。
//!
//! 与语音(G3)的合并上屏:同一会话里拼音和语音互斥,顺序交替。
//! - 语音段进行中(按住到最终结果确认或取消之前),拼音按键、翻页、选词返回 SPEECH_IN_PROGRESS,
//!   组合不变、不发给引擎。重置允许(语音开始前组合已为空,重置是空操作)。
//! - 语音开始时组合必须为空(由语音模块检查,返回 PINYIN_COMPOSING,组合不动)。
//! - 语音段结束之后拼音恢复正常。
//!
//! 失败与状态:
//! - 后端不可用、超时或断开:返回 CAPABILITY_UNAVAILABLE,会话的组合被丢弃。前端应清空预编辑并交还按键。
//!   也就是说,拼音返回 CAPABILITY_UNAVAILABLE 之后,Gateway 上这个会话的组合一定为空。
//! - 会话的组合被丢弃后,后端可能仍持有它(例如调用超时但引擎已经处理)。下次使用前先 reset 后端
//!   (`needs_reset`)。如果 reset 也失败,会话 id 记入 orphans,之后任一拼音调用前重试。
//! - 组合属于一条后端连接(`Link`:登记序号、监督代数与后端代数)。连接断开、换代、传输连接重建、
//!   后端被观察为不可用、或能力不可用时,组合即已丢失:它与当前连接不一致。每次 RPC 进入会话时(`live`)、取得后端句柄后
//!   (`prepare`)、引擎回复之后(`still_linked`)、以及事件流被唤醒时都会比较(`sync_link`)。
//! - 后端在两次前端调用之间重启、且快于健康检查周期(或健康检查根本没有观察到)时,Gateway 没有记录断开,
//!   只有传输连接被 tonic 透明重建。为此 `live` 在组合所在的连接当前可用时先做一次 `GetHealth` 探测:
//!   探测经过的连接若已重建,后端代数已加一,比较即能发现。这样下一次 PinyinPage、PinyinKey(空格)、
//!   PinyinKey(字母)都不会在旧组合上继续,前端被告知组合已丢失。
//! - 探测之后、引擎回复之后再各比较一次:回复的连接必须就是组合记录的那一条,否则这次回复不能记入组合。
//!   探测的代价是每次拼音调用多一次本地 RPC。
//! - 每次丢弃组合都记下"待告知"(`lost_notice`)。告知有两条路,同一次丢失只送达一次:事件流的
//!   PinyinEvents 的 `composition_lost`(立即),或下一次成功的按键、选词结果里的 `composition_lost`。
//!   前端收到后清空预编辑。
//! - 引擎返回的错误文字不转发,只用这里的固定说明,避免把内容带进日志或前端。

use std::sync::Arc;

use crate::gateway::Link;
use crate::{BackendHandle, CallError, Capability};
use pinshuo_proto::client::{self as pb, ClientErrorCode, PageDirection, PinyinOutcome};
use pinshuo_proto::engine::{
    self as eng, pinyin_key_response, pinyin_reset_response, pinyin_select_response, ErrorCode,
    SelectKey,
};
use tokio::sync::MutexGuard;

use super::error::Failure;
use super::session::{Core, Orphan, Session, SessionState};
use super::speech;

/// 候选页大小。Gateway 的常量,随每次键请求传给引擎,并在 `CandidatePage.page_size` 里回显。
pub(crate) const PAGE_SIZE: usize = 5;

pub(super) const VK_SPACE: u32 = 0x20;
pub(super) const VK_PRIOR: u32 = 0x21; // PgUp
pub(super) const VK_NEXT: u32 = 0x22; // PgDn
pub(super) const VK_UP: u32 = 0x26;
pub(super) const VK_DOWN: u32 = 0x28;
pub(super) const VK_DIGIT_1: u32 = 0x31;
pub(super) const VK_DIGIT_5: u32 = 0x35;
pub(super) const VK_LETTER_A: u32 = 0x41;
pub(super) const VK_LETTER_Z: u32 = 0x5A;

/// 拼音组合:Gateway 视角下的一段组合。与引擎的组合一一对应(由 `needs_reset` 管理偏差)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Composition {
    /// 引擎的候选快照号。选词时回传。
    pub snapshot: u64,
    /// 预编辑:尚未上屏的拼音字母。
    pub preedit: String,
    /// 预编辑里的光标位置,由引擎给出,原样回给前端。
    pub cursor: u32,
    /// 全表候选。
    pub texts: Vec<String>,
    /// 高亮项在全表里的下标。它所在的页就是当前页;空表时为 0。
    pub highlight: usize,
    /// 组合产生时所用的后端连接。连接变化后,组合即已丢失(见 `sync_link`)。
    /// 多拼音后端(决策 0009)的组合由多个连接合成,没有单一连接:为 `None`,由 `pinyin_multi` 自己按各路连接检查。
    pub link: Option<Link>,
    /// 多拼音后端(决策 0014)的来源信息,只在 `pinyin_multi` 融合时设置;单后端为 `None`。
    pub note: Option<MultiNote>,
    /// 多拼音后端的读深整合(决策 0018):同一段候选的更早的快照号。读深整合只改第 1 页之后的候选,
    /// 所以用这些快照号选第 1 页的候选仍然有效。单后端和没有读深整合时为空。
    pub earlier: Vec<u64>,
}

/// 融合结果的来源信息,随候选页发给前端,让界面画出"谁给出了哪个候选、谁在参与"。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MultiNote {
    /// 与全表 `texts` 一一对应:给出该候选的引擎 id,按引擎优先级排列。
    pub sources: Vec<Vec<String>>,
    /// 每个配置的拼音后端一项,按配置顺序;`true` 为这一段组合里仍在参与。
    pub lanes: Vec<(String, bool)>,
    /// 第一项(优选)的缘由。
    pub preferred: pb::PreferredReason,
}

impl Composition {
    pub(super) fn page_count(&self) -> usize {
        self.texts.len().div_ceil(PAGE_SIZE)
    }

    pub(super) fn page_index(&self) -> usize {
        self.highlight / PAGE_SIZE
    }

    /// 全表下标 = 当前页起点 + 页内下标。页内下标超出当前页的候选时返回 None。
    pub(super) fn index_in_page(&self, row: usize) -> Option<usize> {
        let index = self.page_index() * PAGE_SIZE + row;
        (index < self.texts.len()).then_some(index)
    }

    /// 上移高亮,不循环。越过页首就翻到上一页。返回状态是否改变。
    pub(super) fn move_up(&mut self) -> bool {
        if self.highlight == 0 {
            return false;
        }
        self.highlight -= 1;
        true
    }

    /// 下移高亮,不循环。越过页末就翻到下一页。返回状态是否改变。
    pub(super) fn move_down(&mut self) -> bool {
        if self.highlight + 1 >= self.texts.len() {
            return false;
        }
        self.highlight += 1;
        true
    }

    /// 上一页:高亮到上一页的第一项。已经是第一页时不变。
    pub(super) fn page_up(&mut self) -> bool {
        let page = self.page_index();
        if page == 0 {
            return false;
        }
        self.highlight = (page - 1) * PAGE_SIZE;
        true
    }

    /// 下一页:高亮到下一页的第一项。已经是最后一页时不变。
    pub(super) fn page_down(&mut self) -> bool {
        let page = self.page_index();
        if page + 1 >= self.page_count() {
            return false;
        }
        self.highlight = (page + 1) * PAGE_SIZE;
        true
    }

    /// 当前页每个候选的来源。没有来源信息(单后端),或与候选数对不上时为空。
    fn page_sources(&self, start: usize, end: usize) -> Vec<pb::CandidateSources> {
        match &self.note {
            Some(note) if note.sources.len() == self.texts.len() => note.sources[start..end]
                .iter()
                .map(|ids| pb::CandidateSources {
                    engine_ids: ids.clone(),
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    fn page_lanes(&self) -> Vec<pb::PinyinLane> {
        self.note.as_ref().map_or_else(Vec::new, |note| {
            note.lanes
                .iter()
                .map(|(id, active)| pb::PinyinLane {
                    engine_id: id.clone(),
                    state: if *active {
                        pb::PinyinLaneState::Active
                    } else {
                        pb::PinyinLaneState::Dropped
                    } as i32,
                })
                .collect()
        })
    }

    /// 当前页的候选页,给 `CandidatePage` 用。
    pub(super) fn candidate_page(&self) -> pb::CandidatePage {
        let start = (self.page_index() * PAGE_SIZE).min(self.texts.len());
        let end = (start + PAGE_SIZE).min(self.texts.len());
        pb::CandidatePage {
            snapshot: self.snapshot,
            page_index: self.page_index() as u32,
            page_count: self.page_count() as u32,
            page_size: PAGE_SIZE as u32,
            total: self.texts.len() as u32,
            texts: self.texts[start..end].to_vec(),
            highlight_in_page: (self.highlight % PAGE_SIZE) as u32,
            sources: self.page_sources(start, end),
            lanes: self.page_lanes(),
            preferred: self.note.as_ref().map_or(0, |n| n.preferred as i32),
        }
    }
}

// ---------------------------------------------------------------------------
// 对外入口:每个 RPC 一个函数。会话的状态锁在函数里取得并持有到返回。
// ---------------------------------------------------------------------------

/// 拼音按键。
pub(crate) async fn key(
    core: &Arc<Core>,
    session: &Arc<Session>,
    key: Option<pb::KeyEvent>,
    context: Option<pb::InputContext>,
    prefer: Vec<String>,
) -> Result<pb::PinyinResult, Failure> {
    // 缺失按键是请求错误;先于状态检查,不占用会话的状态锁。
    let key = key.ok_or_else(|| Failure::invalid_request("缺少按键"))?;
    let vk = key.virtual_key;
    if !(1..=254).contains(&vk) {
        return Err(Failure::invalid_request("按键的虚拟键码超出 1 到 254"));
    }
    let mut st = live(core, session).await?;
    reject_during_speech(&st)?;
    // 输入上下文跟着一次组合:没有组合时的这个按键是第一个按键,换成它带来的上下文(没带就清空);组合中的按键不改它。
    if st.composition.is_none() {
        // 敏感输入框的标记先于 `context_rerank` 读(关了上下文重排也要认,决策 0037):这一段组合都不学习。
        st.no_learn = context
            .as_ref()
            .is_some_and(|c| c.field_kind == pb::InputFieldKind::Sensitive as i32);
        if (VK_LETTER_A..=VK_LETTER_Z).contains(&vk) {
            // 新的一段组合:之前那次写入不再能被退格撤销。
            st.last_write = None;
        }
        st.context = bind_context(core, context);
        st.pinyin_prefer = prefer;
    }
    let mut result = if multi_path(core, &st) {
        let result = super::pinyin_multi::key_locked(core, session, &mut st, key).await?;
        super::pinyin_multi::schedule_deepen(core, session, &mut st);
        result
    } else {
        key_locked(core, session, &mut st, key).await?
    };
    // 组合丢失的告知随第一次成功的按键结果送达(只送达一次)。
    result.composition_lost = take_notice(&mut st);
    Ok(result)
}

/// 按键的主体,在会话的状态锁下执行。
async fn key_locked(
    core: &Core,
    session: &Session,
    mut st: &mut SessionState,
    key: pb::KeyEvent,
) -> Result<pb::PinyinResult, Failure> {
    let vk = key.virtual_key;
    let m = key.modifiers.unwrap_or_default();
    if m.shift || m.control || m.alt || m.meta {
        return Ok(unhandled(&st));
    }

    if st.composition.is_none() {
        // 没有组合:只有字母开始组合,交给引擎;其他键不需要后端。
        if (VK_LETTER_A..=VK_LETTER_Z).contains(&vk) {
            return engine_key(core, session, &mut st, vk).await;
        }
        return Ok(unhandled(&st));
    }

    match vk {
        VK_SPACE => {
            let prepared = prepare(core, session, &mut st).await?;
            let index = composition(&st)?.highlight;
            select_on_engine(core, prepared, session, &mut st, index, SelectKey::Space).await
        }
        VK_DIGIT_1..=VK_DIGIT_5 => {
            let prepared = prepare(core, session, &mut st).await?;
            let row = (vk - VK_DIGIT_1) as usize;
            let index = composition(&st)?.index_in_page(row);
            match index {
                Some(index) => {
                    select_on_engine(core, prepared, session, &mut st, index, SelectKey::Digit)
                        .await
                }
                // 该页没有这个候选:数字被吞掉,组合不变。
                None => composing(&st),
            }
        }
        // 数字 0 和 6 到 9 不发给引擎,交还应用。
        0x30 | 0x36..=0x39 => Ok(unhandled(&st)),
        VK_UP => navigate(core, session, &mut st, Composition::move_up).await,
        VK_DOWN => navigate(core, session, &mut st, Composition::move_down).await,
        VK_PRIOR => navigate(core, session, &mut st, Composition::page_up).await,
        VK_NEXT => navigate(core, session, &mut st, Composition::page_down).await,
        _ => engine_key(core, session, &mut st, vk).await,
    }
}

/// 翻页。没有组合时返回 STALE_CANDIDATES。
pub(crate) async fn page(
    core: &Core,
    session: &Session,
    direction: PageDirection,
) -> Result<pb::CandidatePage, Failure> {
    let mut st = live(core, session).await?;
    reject_during_speech(&st)?;
    if direction == PageDirection::Unspecified {
        return Err(Failure::invalid_request("翻页方向未指定"));
    }
    if st.composition.is_none() {
        return Err(Failure::stale_candidates());
    }
    if multi_path(core, &st) {
        super::pinyin_multi::prepare(core, session, &mut st).await?;
    } else {
        prepare(core, session, &mut st).await?;
    }
    let comp = composition_mut(&mut st)?;
    match direction {
        PageDirection::Previous => comp.page_up(),
        _ => comp.page_down(),
    };
    Ok(comp.candidate_page())
}

/// 这一次按键、翻页、选词或重置走多后端路径吗。组合进行中,看它开始时走的路径(多后端组合才有 `st.multi`),
/// 不随之后登记的后端改变:单后端的组合不会因为第二个后端上线就转到多后端路径。没有组合时看当前的列表。
pub(super) fn multi_path(core: &Core, st: &SessionState) -> bool {
    match st.composition {
        Some(_) => st.multi.is_some(),
        None => super::pinyin_multi::enabled(core),
    }
}

/// 选词:按页内下标。快照非零时必须与当前快照一致。
pub(crate) async fn select(
    core: &Arc<Core>,
    session: &Arc<Session>,
    index_in_page: u32,
    snapshot: u64,
) -> Result<pb::PinyinResult, Failure> {
    let mut st = live(core, session).await?;
    reject_during_speech(&st)?;
    let mut result = if multi_path(core, &st) {
        let result =
            super::pinyin_multi::select_locked(core, session, &mut st, index_in_page, snapshot).await?;
        super::pinyin_multi::schedule_deepen(core, session, &mut st);
        result
    } else {
        select_locked(core, session, &mut st, index_in_page, snapshot).await?
    };
    result.composition_lost = take_notice(&mut st);
    Ok(result)
}

/// 选词的主体,在会话的状态锁下执行。
async fn select_locked(
    core: &Core,
    session: &Session,
    mut st: &mut SessionState,
    index_in_page: u32,
    snapshot: u64,
) -> Result<pb::PinyinResult, Failure> {
    let comp = composition(st)?;
    if snapshot != 0 && snapshot != comp.snapshot {
        return Err(Failure::stale_candidates());
    }
    if index_in_page as usize >= PAGE_SIZE {
        return Err(Failure::invalid_candidate());
    }
    let index = comp
        .index_in_page(index_in_page as usize)
        .ok_or_else(Failure::invalid_candidate)?;
    let prepared = prepare(core, session, &mut st).await?;
    select_on_engine(core, prepared, session, &mut st, index, SelectKey::Digit).await
}

/// 重置:清空组合。后端不可用时,Gateway 上的组合照样清空,后端的 reset 留待下次使用前补做。
///
/// `retract` 为真(前端报告上屏之后的下一个键是退格,决策 0037)且没有组合时,撤销最近一次词库学习。
/// 回执取走就用掉:不论撤没撤成,同一次上屏不会被撤两次。
pub(crate) async fn reset(core: &Core, session: &Session, retract: bool) -> Result<(), Failure> {
    let mut st = live(core, session).await?;
    // 前端主动重置:它已经清空了预编辑,不再需要告知组合丢失。
    st.lost_notice = false;
    if retract && st.composition.is_none() {
        if let (Some(receipt), Some(lexicon)) = (st.last_write.take(), core.lexicon.as_ref()) {
            lexicon.rollback(&receipt);
        }
        // 导出(决策 0049):同一个判断,记一条更正。取走就用掉,不论有没有词库。
        super::decision_log::undone_by_backspace(core, &mut st);
    }
    if st.composition.is_none() && !st.needs_reset {
        return Ok(());
    }
    if multi_path(core, &st) {
        super::pinyin_multi::reset_locked(core, session, &mut st).await;
        return Ok(());
    }
    // 先取得句柄:清掉组合之后就不知道它在哪个后端上了。
    let handle = pinyin_handle_for(core, &st);
    st.composition = None;
    st.needs_reset = true;
    if let Ok(handle) = handle {
        if engine_reset(&handle, &session.id).await.is_ok() {
            st.needs_reset = false;
        }
    }
    Ok(())
}

/// 释放会话时在后端 reset 它的组合。失败由调用方记入 orphans。
pub(crate) async fn release_engine(core: &Core, session_id: &str) -> Result<(), Failure> {
    let handle = pinyin_handle(core)?;
    engine_reset(&handle, session_id).await
}

/// 每个调用后端之前执行的重试 orphans(拼音重置和语音取消)。按记录的顺序做;遇到第一次失败就停,
/// 其余的(包括失败的这一条)留到下次。
pub(crate) async fn retry_orphans(core: &Core) {
    let pending = core.take_orphans();
    if pending.is_empty() {
        return;
    }
    let mut kept: Vec<Orphan> = Vec::new();
    let mut stopped = false;
    for mut orphan in pending {
        if stopped {
            kept.push(orphan);
            continue;
        }
        if orphan.pinyin && super::pinyin_multi::enabled(core) {
            // 多拼音后端:按后端逐个补做 reset。没成功的留在记录里,但不挡住其余记录
            // (一个一直离线的后端不应该让别的会话的清理一直排队)。
            super::pinyin_multi::retry_orphan(core, &mut orphan).await;
        } else if orphan.pinyin {
            let reset = match pinyin_handle(core) {
                Ok(handle) => engine_reset(&handle, &orphan.id).await.is_ok(),
                Err(_) => false,
            };
            if reset {
                orphan.pinyin = false;
            } else {
                stopped = true;
            }
        }
        if !stopped && orphan.speech {
            let done = if orphan.lanes.is_empty() {
                speech::cancel_on_engine(core, &orphan.id, None).await.is_ok()
            } else {
                super::speech_multi::cancel_orphan(core, &mut orphan).await
            };
            if done {
                orphan.speech = false;
            } else {
                stopped = true;
            }
        }
        if orphan.pinyin || orphan.speech {
            kept.push(orphan);
        }
    }
    core.requeue_orphans(kept);
}

// ---------------------------------------------------------------------------
// 后端调用
// ---------------------------------------------------------------------------

/// 取得拼音后端的句柄。每次调用都重新取,不跨状态变化缓存。
fn pinyin_handle(core: &Core) -> Result<BackendHandle, Failure> {
    core.gateway
        .backend_for(Capability::Pinyin)
        .map_err(|_| Failure::unavailable())
}

/// 单后端路径用的后端。进行中的组合用它开始时所在的后端:登记了第二个后端、路由变成多后端之后,组合仍在原来的后端上
/// (决策 0035);没有组合时用当前的路由。
fn pinyin_handle_for(core: &Core, st: &SessionState) -> Result<BackendHandle, Failure> {
    let handle = match st.composition.as_ref().and_then(|comp| comp.link) {
        Some(held) => core.gateway.backend_at(held, Capability::Pinyin),
        None => core.gateway.backend_for(Capability::Pinyin),
    };
    handle.map_err(|_| Failure::unavailable())
}

/// 调用前的准备:先重试 orphans,确认拼音可用,会话需要时先 reset 自己的组合。
///
/// 任何一步失败,组合都被丢弃(之后的按键由前端交还应用)。
async fn prepare(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
) -> Result<BackendHandle, Failure> {
    retry_orphans(core).await;
    let handle = match pinyin_handle_for(core, st) {
        Ok(handle) => handle,
        Err(failure) => return Err(fail(st, failure)),
    };
    // 重试 orphans 时可能等待了后端,连接已经换代:组合不属于新连接,丢弃并告知前端。
    if sync_link(st, Some(handle.link())) {
        return Err(Failure::unavailable());
    }
    if st.needs_reset {
        if let Err(failure) = engine_reset(&handle, &session.id).await {
            return Err(fail(st, failure));
        }
        st.needs_reset = false;
    }
    Ok(handle)
}

async fn engine_key(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    vk: u32,
) -> Result<pb::PinyinResult, Failure> {
    let handle = prepare(core, session, st).await?;
    let link = handle.link();
    let mut client = handle.client();
    let request = eng::PinyinKeyRequest {
        session_id: session.id.clone(),
        key: Some(eng::KeyEvent {
            virtual_key: vk,
            modifiers: None,
        }),
        candidate_page_size: PAGE_SIZE as u32,
        more_keys: Vec::new(),
    };
    // 在 await 之前先记下 needs_reset:若前端在后端回答前取消请求(future 被丢弃),
    // 后端可能已开始组合;保留 needs_reset=true 才能在下次调用或释放会话时清理引擎。
    let prev_needs_reset = st.needs_reset;
    st.needs_reset = true;
    let reply = match handle.call_units(1, client.pinyin_key(request)).await {
        Ok(reply) => reply.into_inner(),
        Err(err) => return Err(fail(st, call_failure(err))),
    };
    if !still_linked(core, link) {
        return Err(fail(st, Failure::unavailable()));
    }
    match reply.outcome {
        Some(pinyin_key_response::Outcome::Result(result)) => apply_engine_result(st, result, link),
        Some(pinyin_key_response::Outcome::Error(error)) => Err(fail_with_prev_reset(
            st,
            prev_needs_reset,
            engine_failure(error.code),
        )),
        None => Err(fail(st, Failure::internal("后端没有返回结果"))),
    }
}

/// 在引擎上选词(空格、数字键或 PinyinSelect),`index` 是全表下标。
async fn select_on_engine(
    core: &Core,
    handle: BackendHandle,
    session: &Session,
    st: &mut SessionState,
    index: usize,
    select_key: SelectKey,
) -> Result<pb::PinyinResult, Failure> {
    // 决策事件导出(决策 0049):选词前拍快照,上屏成功后记一条。空格、回车、数字键选词都经过这里。
    let engine = core.gateway.engine_list(crate::Capability::Pinyin).into_iter().next().unwrap_or_default();
    let snapshot = st.composition.as_ref().and_then(|comp| {
        super::decision_log::PinyinSnapshot::single(
            core,
            st,
            &super::pinyin_multi::letters(&comp.preedit),
            &comp.texts,
            index,
            &engine,
        )
    });
    let result = select_on_engine_inner(core, handle, session, st, index, select_key).await?;
    if let Some(snapshot) = snapshot {
        snapshot.commit(core, st, &result);
    }
    Ok(result)
}

async fn select_on_engine_inner(
    core: &Core,
    handle: BackendHandle,
    session: &Session,
    st: &mut SessionState,
    index: usize,
    select_key: SelectKey,
) -> Result<pb::PinyinResult, Failure> {
    let snapshot = composition(st)?.snapshot;
    let link = handle.link();
    let mut client = handle.client();
    let request = eng::PinyinSelectRequest {
        session_id: session.id.clone(),
        snapshot,
        index: index as u32,
        select_key: select_key as i32,
    };
    // 同 engine_key:先记 needs_reset,防止客户端中途取消导致引擎侧残留组合无法释放。
    let prev_needs_reset = st.needs_reset;
    st.needs_reset = true;
    let reply = match handle.call(client.pinyin_select(request)).await {
        Ok(reply) => reply.into_inner(),
        Err(err) => return Err(fail(st, call_failure(err))),
    };
    if !still_linked(core, link) {
        return Err(fail(st, Failure::unavailable()));
    }
    match reply.outcome {
        Some(pinyin_select_response::Outcome::Result(result)) => {
            apply_engine_result(st, result, link)
        }
        Some(pinyin_select_response::Outcome::Error(error)) => Err(fail_with_prev_reset(
            st,
            prev_needs_reset,
            engine_failure(error.code),
        )),
        None => Err(fail(st, Failure::internal("后端没有返回结果"))),
    }
}

/// 向引擎发出 PinyinReset。
async fn engine_reset(handle: &BackendHandle, session_id: &str) -> Result<(), Failure> {
    let mut client = handle.client();
    let request = eng::PinyinResetRequest {
        session_id: session_id.to_string(),
    };
    let reply = handle
        .call(client.pinyin_reset(request))
        .await
        .map_err(call_failure)?
        .into_inner();
    match reply.outcome {
        Some(pinyin_reset_response::Outcome::Result(_)) => Ok(()),
        Some(pinyin_reset_response::Outcome::Error(error)) => Err(engine_failure(error.code)),
        None => Err(Failure::internal("后端没有返回结果")),
    }
}

/// 只在组合里移动高亮或翻页,不调用引擎。仍然检查后端可用,保证"组合存在时拼音可用"的约定。
async fn navigate(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    step: fn(&mut Composition) -> bool,
) -> Result<pb::PinyinResult, Failure> {
    prepare(core, session, st).await?;
    let comp = composition_mut(st)?;
    step(comp);
    composing(st)
}

// ---------------------------------------------------------------------------
// 引擎结果到客户端结果
// ---------------------------------------------------------------------------

/// 把引擎的结果写进会话状态,并返回给前端的结果。
fn apply_engine_result(
    st: &mut SessionState,
    result: eng::PinyinResult,
    link: Link,
) -> Result<pb::PinyinResult, Failure> {
    let code = eng::PinyinCode::try_from(result.code).unwrap_or(eng::PinyinCode::Unspecified);
    let mut commit_text = String::new();
    match code {
        eng::PinyinCode::Composing | eng::PinyinCode::Committed => {
            if code == eng::PinyinCode::Committed {
                commit_text = result.commit_text.clone();
            }
            if result.preedit.is_empty() {
                st.composition = None;
            } else {
                let Some(list) = result.candidates else {
                    return Err(fail(st, Failure::internal("后端有预编辑却没有候选")));
                };
                if list.page_size as usize != PAGE_SIZE {
                    return Err(fail(
                        st,
                        Failure::internal("后端的候选页大小与 Gateway 不一致"),
                    ));
                }
                st.composition = Some(Composition {
                    snapshot: list.snapshot,
                    preedit: result.preedit,
                    cursor: result.cursor,
                    texts: list.texts,
                    highlight: 0,
                    link: Some(link),
                    note: None,
                    earlier: Vec::new(),
                });
            }
        }
        eng::PinyinCode::Cancelled => st.composition = None,
        eng::PinyinCode::Unhandled => {}
        eng::PinyinCode::Unspecified => {
            return Err(fail(st, Failure::internal("后端返回了未指定的拼音结果")));
        }
    }
    st.needs_reset = false;
    let outcome = match code {
        eng::PinyinCode::Composing => PinyinOutcome::Composing,
        eng::PinyinCode::Committed => PinyinOutcome::Committed,
        eng::PinyinCode::Cancelled => PinyinOutcome::Cancelled,
        _ => PinyinOutcome::Unhandled,
    };
    Ok(result_of(outcome, commit_text, st.composition.as_ref()))
}

pub(super) fn result_of(
    code: PinyinOutcome,
    commit_text: String,
    comp: Option<&Composition>,
) -> pb::PinyinResult {
    match comp {
        Some(comp) => pb::PinyinResult {
            code: code as i32,
            commit_text,
            preedit: comp.preedit.clone(),
            cursor: comp.cursor,
            page: Some(comp.candidate_page()),
            composition_lost: false,
        },
        None => pb::PinyinResult {
            code: code as i32,
            commit_text,
            preedit: String::new(),
            cursor: 0,
            page: None,
            composition_lost: false,
        },
    }
}

pub(super) fn unhandled(st: &SessionState) -> pb::PinyinResult {
    result_of(
        PinyinOutcome::Unhandled,
        String::new(),
        st.composition.as_ref(),
    )
}

pub(super) fn composing(st: &SessionState) -> Result<pb::PinyinResult, Failure> {
    Ok(result_of(
        PinyinOutcome::Composing,
        String::new(),
        Some(composition(st)?),
    ))
}

// ---------------------------------------------------------------------------
// 错误映射与会话状态
// ---------------------------------------------------------------------------

/// 引擎的业务错误 → 客户端错误。引擎的说明文字不转发。
fn engine_failure(code: i32) -> Failure {
    match ErrorCode::try_from(code).unwrap_or(ErrorCode::Unspecified) {
        ErrorCode::InvalidRequest | ErrorCode::InvalidKey => {
            Failure::invalid_request("后端拒绝了请求参数")
        }
        ErrorCode::EngineUnavailable => Failure::unavailable(),
        ErrorCode::EngineHeldByPinyin | ErrorCode::EngineHeldBySpeech => {
            Failure::new(ClientErrorCode::EngineBusy, "引擎正被另一个会话占用", true)
        }
        ErrorCode::SessionSpeechInProgress => Failure::new(
            ClientErrorCode::SpeechInProgress,
            "同一会话的语音尚未结束",
            true,
        ),
        ErrorCode::InvalidCandidate => Failure::new(
            ClientErrorCode::InvalidCandidate,
            "候选下标与后端不一致",
            true,
        ),
        ErrorCode::StaleSnapshot => {
            Failure::new(ClientErrorCode::StaleCandidates, "候选快照已过期", true)
        }
        _ => Failure::internal("后端返回了无法解释的结果"),
    }
}

/// 传输层失败(超时、断开、连接中断,或后端返回 gRPC 错误)→ 能力不可用。
fn call_failure(_: CallError) -> Failure {
    Failure::unavailable()
}

/// 失败时的状态处理:会失效的失败丢弃组合,并标记需要 reset。
fn fail(st: &mut SessionState, failure: Failure) -> Failure {
    if failure.invalidates {
        discard(st);
    }
    failure
}

/// 在已预先置位 `needs_reset` 的调用中,若业务错误不会使组合失效(例如参数错误),恢复调用前的 `needs_reset`。
fn fail_with_prev_reset(
    st: &mut SessionState,
    prev_needs_reset: bool,
    failure: Failure,
) -> Failure {
    if failure.invalidates {
        discard(st);
    } else {
        st.needs_reset = prev_needs_reset;
    }
    failure
}

/// 丢弃组合。后端可能仍持有它,所以标记需要 reset;确实丢弃了组合时记下待告知前端。
pub(super) fn discard(st: &mut SessionState) {
    if st.composition.take().is_some() {
        st.lost_notice = true;
    }
    st.multi = None;
    st.needs_reset = true;
}

/// 会话的拼音组合当前所属的连接,用来 `sync_link`。进行中的组合看它自己的后端:单后端组合开始之后登记了
/// 第二个后端,路由变成多后端,组合仍在原来的后端上进行,不能因此丢弃(决策 0035)。没有组合时看当前的路由。
pub(crate) fn current_link(core: &Core, st: &SessionState) -> Option<Link> {
    match st.composition.as_ref().and_then(|comp| comp.link) {
        Some(link) => core.gateway.current_link_of(link),
        None => core.gateway.link_for(Capability::Pinyin),
    }
}

/// 组合所属的连接不是 `current` 时丢弃组合:连接断开、换代,或能力不可用(`current` 为 `None`)。
/// 返回是否丢弃了组合。没有组合时什么也不做。
///
/// 事件流和每次 RPC 都调用它,所以组合丢失不依赖前端的下一次调用。
pub(crate) fn sync_link(st: &mut SessionState, current: Option<Link>) -> bool {
    let moved = matches!(
        &st.composition,
        Some(comp) if comp.link.is_some_and(|link| Some(link) != current)
    );
    if moved {
        discard(st);
    }
    moved
}

/// 取得并清零待告知的组合丢失。
pub(crate) fn take_notice(st: &mut SessionState) -> bool {
    std::mem::take(&mut st.lost_notice)
}

/// 取得会话的状态锁。会话已释放时返回 UNKNOWN_SESSION。
///
/// 把前端带来的输入上下文清理成这一次组合用的上下文(决策 0022)。关闭(`context_rerank = false`)、没带、为空或来自敏感输入框
/// 时没有上下文。这里不写日志:上下文的内容属于隐私,数量也没有排查价值。
fn bind_context(core: &Core, raw: Option<pb::InputContext>) -> Option<super::context::Context> {
    let section = &core.gateway.config().gateway;
    if !section.context_rerank {
        return None;
    }
    let profiles = super::context::profile_dir(section.context_dir.as_deref());
    super::context::Context::from_proto(raw?, profiles.as_deref())
}

/// 取得之后,若拼音当前可用,先经当前连接做一次探测(见 [`confirm_transport`]),再与当前拼音连接比较,
/// 组合已经不属于当前连接时丢弃它。
pub(crate) async fn live<'a>(
    core: &Core,
    session: &'a Session,
) -> Result<MutexGuard<'a, SessionState>, Failure> {
    let mut st = session.state.lock().await;
    if st.closed {
        return Err(Failure::unknown_session());
    }
    if core.gateway.link_for(Capability::Pinyin).is_some() {
        confirm_transport(core).await;
    }
    let current = current_link(core, &st);
    sync_link(&mut st, current);
    // 拼音调用前补做待取消的语音会话(收尾或释放时取消失败留下的),不等待后端重连。
    speech::settle(core, &mut st, &session.id).await;
    Ok(st)
}

/// 经当前拼音连接做一次健康探测(GetHealth),调用有超时上限。结果不用:它的作用是让传输连接在
/// 读取组合之前完成重建(若后端已在两次调用之间重启,tonic 在这里透明重连并使后端代数加一)。
/// 探测失败时,句柄的 `call` 已经把拼音标为不可用,随后的 `sync_link` 会丢弃组合。
async fn confirm_transport(core: &Core) {
    let Ok(handle) = pinyin_handle(core) else {
        return;
    };
    let mut client = handle.client();
    let _ = handle
        .call(client.get_health(eng::GetHealthRequest {}))
        .await;
}

/// 引擎回复之后:拼音连接仍是调用前取得的那一条。不是时,回复不能确定来自组合所在的连接,
/// 调用方应按传输失败处理(丢弃组合,不记入结果)。
fn still_linked(core: &Core, link: Link) -> bool {
    // 看的是这一路自己的后端,不是拼音的路由:登记了第二个后端之后路由变成多后端,单后端的组合仍在原来的后端上。
    core.gateway.current_link_of(link) == Some(link)
}

/// 语音段进行中时拼音按键、翻页和选词被拒绝:返回 SPEECH_IN_PROGRESS,组合和引擎都不动。
pub(super) fn reject_during_speech(st: &SessionState) -> Result<(), Failure> {
    if st.speech.is_some() {
        return Err(Failure::speech_in_progress());
    }
    Ok(())
}

pub(super) fn composition(st: &SessionState) -> Result<&Composition, Failure> {
    st.composition
        .as_ref()
        .ok_or_else(Failure::stale_candidates)
}

pub(super) fn composition_mut(st: &mut SessionState) -> Result<&mut Composition, Failure> {
    st.composition
        .as_mut()
        .ok_or_else(Failure::stale_candidates)
}
