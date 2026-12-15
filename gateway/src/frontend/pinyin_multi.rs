//! 多拼音后端(决策 0009):一次按键同时交给每个拼音后端,候选按名次融合后给前端。
//!
//! 单后端的路径(`pinyin.rs`)不变;配置了两个以上 `gateway.pinyin_engines` 时,`pinyin.rs` 的入口转到这里。
//!
//! 状态:
//! - 每个后端在自己那里持有这个会话的组合(预编辑、候选快照)。Gateway 记下每一路的连接、快照和全表候选
//!   (`Lane`),以及融合后的候选(`Multi::merged`)。前端看到的是融合后的候选;`Composition` 是它的视图
//!   (`link` 为空,快照号由 Gateway 分配)。
//! - 融合在 `pinyin_merge.rs`(RRF 加首位锚定)。锚定后端是还在组合里的、配置里排得最前的那个。
//!
//! 按键:
//! - 字母、退格、Esc 等转发给引擎的键,并发发给组合里的每一路。锚定后端等到它自己的请求超时;
//!   其余后端超过 `pinyin_lane_wait_ms` 还没回答,这一路就退出本段组合(它的状态已不可信,记为"待重置"),
//!   下一段组合开始前重置并重新加入。结果码或预编辑与锚定后端不一致的,同样退出。
//! - 空格、数字、翻页、上下键只在 Gateway 里处理,规则与单后端完全相同。
//!
//! 选词(空格、数字键、PinyinSelect):
//! - 在融合候选的来源后端上选词(优先级最高的先),也在其他给出同一个候选(同样的字、同样的消耗长度)的后端上选词,
//!   让它们各自的引擎也学到这次选择。
//! - 没有这个候选的后端,以及选词结果与来源后端不一致的后端,重置后把剩余拼音逐个字母重放进去,
//!   这样部分选词之后各路的预编辑仍然一致。重放失败或超时的后端退出本段组合;按它自己的耗时估计在
//!   `pinyin_lane_wait_ms` 内放不完的,不重放、直接退出。
//! - 来源后端比 `pinyin_lane_wait_ms` 还慢、而别的后端已经选定同一个候选时,改用其中最快的一路作来源,
//!   不再等慢的那一路(它退出本段组合,不做重放)。前端对选词的等待有上限,等下去上屏文字会丢。
//! - 选词超过 250 毫秒时记一行分段耗时(来源后端选词、各路选词、重放),只有后端 id、字母数和毫秒数。
//!
//! 失败:
//! - 只有一路出问题(断开、超时、不一致):这一路退出,组合在其余后端上继续,候选按剩余后端重新融合,
//!   快照号加一(前端旧快照上的选词返回 STALE_CANDIDATES)。
//! - 一路也不剩:与单后端一样,丢弃组合,返回 CAPABILITY_UNAVAILABLE,并告知前端组合已丢失。
//! - 后端在两次按键之间重启:每次调用先对组合里的每一路做一次 `GetHealth` 探测,再比较连接,
//!   所以不依赖健康检查的周期。事件流不检查多拼音的连接,组合丢失在下一次调用时发现。

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use futures_util::stream::{FuturesUnordered, StreamExt};
use pinshuo_proto::client::{self as pb, pinyin_event, PinyinOutcome};
use pinshuo_proto::engine::{
    self as eng, pinyin_candidates_response, pinyin_key_response, pinyin_reset_response,
    pinyin_select_response, SelectKey,
};

use crate::gateway::Link;

use super::error::Failure;
use super::lane_health::{LaneStatus, Miss};
use super::pinyin::{
    self, composing, composition, composition_mut, result_of, unhandled, Composition, PAGE_SIZE,
    VK_DIGIT_1, VK_DIGIT_5, VK_DOWN, VK_LETTER_A, VK_LETTER_Z, VK_NEXT, VK_PRIOR, VK_SPACE, VK_UP,
};
use super::context::{rerank, Context};
use super::pinyin_merge::{merge, normalize_consumed, LaneList, Merged};
use super::pinyin::MultiNote;
use super::session::{Core, Orphan, Session, SessionState};

/// 融合结果保留几页(决策 0018)。各引擎读到的更深的候选融合之后,只保留前几页。
const MERGED_PAGES: usize = 3;

/// 组合里的一路:一个拼音后端和它这一段组合的状态。
#[derive(Debug, Clone)]
pub(crate) struct Lane {
    /// 在 `pinyin_engines` 里的下标,也是优先级。
    pub index: usize,
    pub id: String,
    /// 这一路的组合所属的连接。连接变化后这一路退出。
    pub link: Link,
    /// 这一路引擎的候选快照号。选词时回传给它。
    pub snapshot: u64,
    /// 这一路引擎的全表候选和每个候选消耗的拼音字母数。
    pub texts: Vec<String>,
    pub consumed: Vec<u32>,
    /// 这一路引擎自己的预编辑(写法可能带撇号)。读深拿到的 `consumed_lens` 按它换算成字母数。
    pub preedit: String,
}

/// 多拼音后端的组合状态。
#[derive(Debug, Clone)]
pub(crate) struct Multi {
    /// 配置里的全部拼音后端(`pinyin_engines`),按优先级;不在 `lanes` 里的就是这一段组合已退出的。
    pub all_ids: Vec<String>,
    pub lanes: Vec<Lane>,
    /// 融合后的候选,与 `Composition::texts` 一一对应。
    pub merged: Vec<Merged>,
}

/// 拼音列表(写的或自动推导的)有两个以上后端。
pub(super) fn enabled(core: &Core) -> bool {
    core.gateway.multi_pinyin()
}

/// 一段组合参与的后端下标(`configured` 里的下标,保持配置顺序):配置里与偏好 `prefer` 的交集中连得上(`usable`)的。
/// 规则与语音(`speech_multi::select`)相同:偏好为空,用全部连得上的;偏好与配置没有交集时忽略偏好;
/// 交集里的后端一个都连不上时也忽略偏好,用全部连得上的(输入不能因为偏好而打不出字)。
pub(super) fn choose_lanes(
    configured: &[String],
    prefer: &[String],
    usable: impl Fn(&str) -> bool,
) -> Vec<usize> {
    let (chosen, _) = super::speech_multi::select(configured, prefer);
    let pick = |allowed: &[String]| -> Vec<usize> {
        (0..configured.len())
            .filter(|&i| allowed.contains(&configured[i]) && usable(&configured[i]))
            .collect()
    };
    let picked = pick(&chosen);
    if picked.is_empty() && chosen.len() < configured.len() {
        pick(configured)
    } else {
        picked
    }
}

/// 新组合的锚定后端:偏好里排在配置前面的那个(和 `choose_lanes` 同样的规则,但不看健康状态)。
/// 真正的锚定要等重置结果出来才定,所以 `clean_dirty` 用它决定哪一路的重置失败不记入淘汰。
pub(super) fn anchor_candidate(configured: &[String], prefer: &[String]) -> Option<String> {
    choose_lanes(configured, prefer, |_| true)
        .first()
        .map(|&i| configured[i].clone())
}

/// 当前的拼音后端列表,按优先级。每次调用都读登记表,所以要在一个函数里用多次时先存进局部变量。
pub(super) fn ids(core: &Core) -> Vec<String> {
    core.gateway.engine_list(crate::status::Capability::Pinyin)
}

/// 释放会话时需要重置的后端:组合里的和待重置的。
pub(super) fn held_lanes(st: &SessionState) -> Vec<String> {
    let mut held: BTreeSet<String> = st.lane_dirty.clone();
    if let Some(multi) = &st.multi {
        held.extend(multi.lanes.iter().map(|lane| lane.id.clone()));
    }
    held.into_iter().collect()
}

// ---------------------------------------------------------------------------
// 对外入口(由 pinyin.rs 在多后端时转来)
// ---------------------------------------------------------------------------

/// 按键的主体,在会话的状态锁下执行。规则与 `pinyin::key_locked` 相同,区别在发给引擎的那几步。
pub(super) async fn key_locked(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    key: pb::KeyEvent,
) -> Result<pb::PinyinResult, Failure> {
    let vk = key.virtual_key;
    let m = key.modifiers.unwrap_or_default();
    if m.shift || m.control || m.alt || m.meta {
        return Ok(unhandled(st));
    }
    // 新的按键:正在后台读深的任务作废(它读的是上一个按键的候选)。
    cancel_deepen(st);

    if st.composition.is_none() {
        if (VK_LETTER_A..=VK_LETTER_Z).contains(&vk) {
            return engine_key(core, session, st, vk).await;
        }
        return Ok(unhandled(st));
    }

    match vk {
        VK_SPACE => {
            prepare(core, session, st).await?;
            let index = composition(st)?.highlight;
            select_on_lanes(core, session, st, index, SelectKey::Space).await
        }
        VK_DIGIT_1..=VK_DIGIT_5 => {
            prepare(core, session, st).await?;
            let row = (vk - VK_DIGIT_1) as usize;
            match composition(st)?.index_in_page(row) {
                Some(index) => select_on_lanes(core, session, st, index, SelectKey::Digit).await,
                None => composing(st),
            }
        }
        0x30 | 0x36..=0x39 => Ok(unhandled(st)),
        VK_UP => navigate(core, session, st, Composition::move_up).await,
        VK_DOWN => navigate(core, session, st, Composition::move_down).await,
        VK_PRIOR => navigate(core, session, st, Composition::page_up).await,
        VK_NEXT => navigate(core, session, st, Composition::page_down).await,
        _ => engine_key(core, session, st, vk).await,
    }
}

/// 选词的主体:按页内下标,快照非零时必须与当前合并快照一致。
pub(super) async fn select_locked(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    index_in_page: u32,
    snapshot: u64,
) -> Result<pb::PinyinResult, Failure> {
    cancel_deepen(st);
    if !snapshot_accepted(composition(st)?, snapshot) {
        return Err(Failure::stale_candidates());
    }
    if index_in_page as usize >= PAGE_SIZE {
        return Err(Failure::invalid_candidate());
    }
    composition(st)?
        .index_in_page(index_in_page as usize)
        .ok_or_else(Failure::invalid_candidate)?;
    // 准备时可能有一路退出,候选随之重新融合、快照号加一:再校验一次。
    prepare(core, session, st).await?;
    let comp = composition(st)?;
    if !snapshot_accepted(comp, snapshot) {
        return Err(Failure::stale_candidates());
    }
    let index = comp
        .index_in_page(index_in_page as usize)
        .ok_or_else(Failure::invalid_candidate)?;
    select_on_lanes(core, session, st, index, SelectKey::Digit).await
}

/// 重置:清空组合,并在组合里的和待重置的每一路后端上 reset。失败的留在待重置里,下次组合开始前重试。
pub(super) async fn reset_locked(core: &Core, session: &Session, st: &mut SessionState) {
    cancel_deepen(st);
    let mut held = held_lanes(st);
    held.retain(|id| ids(core).contains(id));
    st.composition = None;
    st.multi = None;
    st.lane_dirty.extend(held.iter().cloned());
    let results = join_all(held.iter().map(|id| call_reset(core, id, &session.id))).await;
    for (id, ok) in held.iter().zip(results) {
        if ok {
            st.lane_dirty.remove(id);
        }
    }
    sync_needs_reset(st);
}

/// 释放会话时重置这些后端(`lanes` 为空时重置全部配置的拼音后端)。返回没有成功的后端 id。
pub(super) async fn release_lanes(core: &Core, session_id: &str, lanes: &[String]) -> Vec<String> {
    let targets: Vec<String> = if lanes.is_empty() {
        ids(core).to_vec()
    } else {
        lanes.to_vec()
    };
    let results = join_all(targets.iter().map(|id| call_reset(core, id, session_id))).await;
    targets
        .into_iter()
        .zip(results)
        .filter_map(|(id, ok)| (!ok).then_some(id))
        .collect()
}

/// 补做一条记录里还没成功的拼音 reset。成功的后端从记录里移除;全部成功时 `pinyin` 清零。
pub(super) async fn retry_orphan(core: &Core, orphan: &mut Orphan) {
    let pending = release_lanes(core, &orphan.id, &orphan.pinyin_lanes).await;
    orphan.pinyin_lanes = pending;
    orphan.pinyin = !orphan.pinyin_lanes.is_empty();
}

/// 每次调用前的准备:补做 orphans;组合在时,对每一路探测并检查连接,不再属于当前连接的退出。
pub(super) async fn prepare(
    core: &Core,
    _session: &Session,
    st: &mut SessionState,
) -> Result<(), Failure> {
    pinyin::retry_orphans(core).await;
    if st.multi.is_none() {
        return Ok(());
    }
    // 探测:让传输连接在比较之前完成重建(后端在两次调用之间重启时,tonic 在这里透明重连,代数加一)。
    let wait = core.gateway.config().gateway.pinyin_lane_wait();
    let lane_ids: Vec<String> = st
        .multi
        .iter()
        .flat_map(|multi| multi.lanes.iter().map(|lane| lane.id.clone()))
        .collect();
    join_all(
        lane_ids
            .iter()
            .map(|id| within(Some(wait), probe(core, id))),
    )
    .await;
    sync_lanes(core, st)
}

// ---------------------------------------------------------------------------
// 按键与选词
// ---------------------------------------------------------------------------

/// 只在组合里移动高亮或翻页,不调用引擎。
async fn navigate(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    step: fn(&mut Composition) -> bool,
) -> Result<pb::PinyinResult, Failure> {
    prepare(core, session, st).await?;
    step(composition_mut(st)?);
    composing(st)
}

/// 把一个要转发给引擎的键并发发给组合里的每一路,再融合。
async fn engine_key(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    vk: u32,
) -> Result<pb::PinyinResult, Failure> {
    prepare(core, session, st).await?;
    // 组合进行中,下标和 `Lane.index` 都指向组合开始时的列表(`Multi::all_ids`),登记表之后的变化不影响它。
    // 只有新组合才读当前的列表。
    let ids = composition_ids(core, st);
    let wait = core.gateway.config().gateway.pinyin_lane_wait();

    let (participants, in_composition): (Vec<usize>, bool) = match &st.multi {
        Some(multi) => (multi.lanes.iter().map(|lane| lane.index).collect(), true),
        None => {
            // 新的一段组合:先把待重置的后端重置掉,重置成功的加入。
            clean_dirty(core, session, st, wait).await;
            // 前端这一段组合的偏好(设置面板里关掉的后端不参与):没有偏好、没有交集或选中的都连不上时用全部。
            let fresh = choose_lanes(&ids, &st.pinyin_prefer, |id| {
                !st.lane_dirty.contains(id) && core.gateway.pinyin_link_of(id).is_some()
            });
            (fresh, false)
        }
    };
    if participants.is_empty() {
        return Err(fail(st, Failure::unavailable()));
    }
    let anchor = participants[0];

    // 慢路淘汰(决策 0021 第 10 条):次要路预计赶不上、或被淘汰冷却中的,这次不问。
    // 锚定后端永远问。组合里已有的路这次不问就跟不上后面的键,所以它退出本段组合(留在待重置里)。
    let now = Instant::now();
    let asked: Vec<usize> = {
        let mut health = core.health();
        participants
            .iter()
            .copied()
            .filter(|&i| {
                i == anchor || health.admit(&ids[i], now, 1, wait, false).sends()
            })
            .collect()
    };
    // 先把参与的后端记为待重置,成功处理之后再清掉:前端在后端回答前取消请求(future 被丢弃)时,
    // 后端可能已经开始组合,留着标记才能在下次清理它(与单后端的 needs_reset 同理)。
    // 组合里已有而这次没问的路,状态已经落后,同样记为待重置。
    let marked = if in_composition { &participants } else { &asked };
    for &i in marked {
        st.lane_dirty.insert(ids[i].clone());
    }
    sync_needs_reset(st);

    let timed = join_all(asked.iter().map(|&i| {
        let id = &ids[i];
        async move {
            let limit = (i != anchor).then_some(wait);
            let started = Instant::now();
            let reply = within(limit, call_key(core, id, &session.id, vk)).await;
            (i, reply, started.elapsed())
        }
    }))
    .await;
    record_health(core, &ids, anchor, wait, &timed);
    let replies = timed.into_iter().map(|(i, reply, _)| (i, reply)).collect();
    apply_key_replies(st, &ids, replies)
}

/// 这一次操作用的拼音后端列表(下标的含义):组合进行中用组合自己的快照,否则用登记表当前的列表。
/// 调用方在一个函数里只调用一次,之后都用这份副本,所以函数里看到的列表前后一致。
fn composition_ids(core: &Core, st: &SessionState) -> Vec<String> {
    match &st.multi {
        Some(multi) => multi.all_ids.clone(),
        None => ids(core),
    }
}

/// 在一路后端上选词,并量耗时。`limit` 为空表示一直等(来源后端)。
async fn timed_select(
    core: &Core,
    lane: &Lane,
    session_id: &str,
    index_in_lane: u32,
    select_key: SelectKey,
    limit: Option<Duration>,
) -> (usize, Option<(Link, eng::PinyinResult)>, Duration) {
    let started = Instant::now();
    let reply = within(
        limit,
        call_select(core, &lane.id, session_id, lane.snapshot, index_in_lane, select_key),
    )
    .await;
    (lane.index, reply, started.elapsed())
}

/// 选词超过这个时间就记一行分段耗时(只有后端 id、字母数和毫秒数,没有任何文字)。
const SLOW_SELECT_LOG: Duration = Duration::from_millis(250);

/// 选词慢时记一行分段耗时:来源后端选词、各路选词、重放剩余拼音各花了多少。前端的调用期限只有 700 毫秒,
/// 选词总耗时靠近它时,前端会放弃等待而丢掉上屏文字,所以这条日志用来看时间花在哪一段。
fn log_slow_select(
    ids: &[String],
    origin: usize,
    remaining_letters: usize,
    total: Duration,
    promoted: bool,
    select: (Duration, &[(usize, Duration)]),
    realign: (Duration, &[(usize, Duration, bool)]),
    skipped: &[usize],
) {
    if total < SLOW_SELECT_LOG {
        return;
    }
    let ms = |d: Duration| d.as_millis();
    let selects: Vec<String> = select
        .1
        .iter()
        .map(|(i, took)| format!("{}{}={}ms", ids[*i], if *i == origin { "(来源)" } else { "" }, ms(*took)))
        .collect();
    let mut realigns: Vec<String> = realign
        .1
        .iter()
        .map(|(i, took, ok)| {
            format!(
                "{}{}={}ms{}",
                ids[*i],
                if *i == origin { "(来源)" } else { "" },
                ms(*took),
                if *ok { "" } else { "(未完成)" }
            )
        })
        .collect();
    realigns.extend(skipped.iter().map(|i| format!("{}=跳过(估计放不完)", ids[*i])));
    eprintln!(
        "多拼音选词偏慢:共 {} ms,{}剩余拼音 {} 个字母;选词 {} ms [{}];重放 {} ms [{}]",
        ms(total),
        if promoted { "来源后端太慢,改用最快的一路;" } else { "" },
        remaining_letters,
        ms(select.0),
        selects.join(" "),
        ms(realign.0),
        realigns.join(" ")
    );
}

/// 一路这一轮的结果:后端下标、回答(`None` 为没答上)、耗时。
type TimedReply = (usize, Option<(Link, eng::PinyinResult)>, Duration);

/// 把这一轮各路的结果记进健康记录。没回答的次要路:等满了期限的算超时(说明至少这么慢),否则算出错。
/// 锚定后端只记数、不淘汰。一路刚被淘汰时打一行日志(只有后端 id)。
fn record_health(
    core: &Core,
    ids: &[String],
    anchor: usize,
    wait: Duration,
    timed: &[TimedReply],
) {
    let now = Instant::now();
    let mut health = core.health();
    for (i, reply, elapsed) in timed {
        let id = &ids[*i];
        let protected = *i == anchor;
        match reply {
            Some(_) => health.record_ok(id, now, 1, *elapsed),
            None => {
                let before = health.status(id);
                let miss = if *elapsed >= wait.mul_f32(0.9) {
                    Miss::Timeout { waited: *elapsed }
                } else {
                    Miss::Error
                };
                health.record_miss(id, now, 1, miss, protected);
                if matches!(before, LaneStatus::Active | LaneStatus::Probing)
                    && matches!(health.status(id), LaneStatus::Benched { .. })
                {
                    eprintln!("多拼音后端:{id} 连续没有赶上,淘汰出队(第 {} 次)", health.evictions(id));
                }
            }
        }
    }
}

/// 各路的按键结果 → 会话状态和前端结果。
fn apply_key_replies(
    st: &mut SessionState,
    ids: &[String],
    replies: Vec<(usize, Option<(Link, eng::PinyinResult)>)>,
) -> Result<pb::PinyinResult, Failure> {
    let Some(first) = replies.iter().position(|(_, reply)| reply.is_some()) else {
        return Err(fail(st, Failure::unavailable()));
    };
    let (anchor_code, anchor_preedit) = {
        let (_, Some((_, result))) = &replies[first] else {
            unreachable!("上面已确认这一路有结果")
        };
        (result.code, result.preedit.clone())
    };
    let code = eng::PinyinCode::try_from(anchor_code).unwrap_or(eng::PinyinCode::Unspecified);
    if code == eng::PinyinCode::Unspecified {
        return Err(fail(st, Failure::internal("后端返回了未指定的拼音结果")));
    }

    // 与锚定后端结果码和拼音字母都一致的才算数;其余的保持"待重置",退出这段组合。
    // 只比字母:各后端的预编辑写法可以不同(有的用撇号分音节,有的不用)。
    let anchor_letters = letters(&anchor_preedit);
    let mut good: Vec<(usize, Link, eng::PinyinResult)> = Vec::new();
    for (i, reply) in replies {
        if let Some((link, result)) = reply {
            if result.code == anchor_code && letters(&result.preedit) == anchor_letters {
                st.lane_dirty.remove(&ids[i]);
                good.push((i, link, result));
            }
        }
    }
    let commit_text = if code == eng::PinyinCode::Committed {
        good[0].2.commit_text.clone()
    } else {
        String::new()
    };

    match code {
        eng::PinyinCode::Composing | eng::PinyinCode::Committed => {
            if anchor_preedit.is_empty() {
                clear_composition(st);
            } else {
                install(st, ids, good)?;
            }
        }
        eng::PinyinCode::Cancelled => clear_composition(st),
        // 引擎没有处理这个键:组合不变。(只有按键路径会到这里。)
        eng::PinyinCode::Unhandled | eng::PinyinCode::Unspecified => {}
    }
    sync_needs_reset(st);
    let outcome = match code {
        eng::PinyinCode::Composing => PinyinOutcome::Composing,
        eng::PinyinCode::Committed => PinyinOutcome::Committed,
        eng::PinyinCode::Cancelled => PinyinOutcome::Cancelled,
        _ => PinyinOutcome::Unhandled,
    };
    Ok(result_of(outcome, commit_text, st.composition.as_ref()))
}

/// 在融合候选的来源后端上选词,并让其余各路的预编辑对齐到选词之后的剩余拼音。`index` 是融合候选的全表下标。
async fn select_on_lanes(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    index: usize,
    select_key: SelectKey,
) -> Result<pb::PinyinResult, Failure> {
    let ids = composition_ids(core, st);
    let wait = core.gateway.config().gateway.pinyin_lane_wait();
    let (merged, lanes) = {
        let multi = st.multi.as_ref().ok_or_else(Failure::stale_candidates)?;
        let merged = multi
            .merged
            .get(index)
            .cloned()
            .ok_or_else(Failure::invalid_candidate)?;
        (merged, multi.lanes.clone())
    };
    let origin = merged.primary().lane;

    // 先把组合里的各路记为待重置(同按键)。
    for lane in &lanes {
        st.lane_dirty.insert(lane.id.clone());
    }
    sync_needs_reset(st);

    // 第一步:在给出这个候选的每一路上选词。来源后端(优先级最高的)可以一直等,其余的限时 `wait`。
    // 但来源后端比 `wait` 还慢、而别的后端已经带着同一个候选选完了(上屏文字一致,见下面的对齐检查)时,
    // 不再等来源后端:前端的调用期限只有几百毫秒,等下去上屏文字就会因前端放弃而丢掉(实测搜狗在剩余拼音
    // 很长时单次选词要 0.3 到 1 秒)。来源后端那一路不对齐,按下面的规则退出本段组合,下一段组合再加入。
    let select_started = Instant::now();
    let mut origin_call = None;
    let mut secondary_calls = Vec::new();
    for source in &merged.sources {
        let Some(lane) = lanes.iter().find(|lane| lane.index == source.lane) else {
            continue;
        };
        let index_in_lane = source.index as u32;
        if source.lane == origin {
            origin_call = Some(Box::pin(timed_select(
                core, lane, &session.id, index_in_lane, select_key, None,
            )));
        } else {
            secondary_calls.push(timed_select(
                core, lane, &session.id, index_in_lane, select_key, Some(wait),
            ));
        }
    }
    let mut selected_timed: Vec<(usize, Option<(Link, eng::PinyinResult)>, Duration)> = Vec::new();
    let mut origin = origin;
    let mut promoted = false;
    match origin_call.as_mut() {
        None => selected_timed.extend(join_all(secondary_calls).await),
        Some(call) => {
            let (secondary, first) = futures_util::future::join(
                join_all(secondary_calls),
                tokio::time::timeout(wait, &mut *call),
            )
            .await;
            selected_timed.extend(secondary);
            match first {
                Ok(reply) => selected_timed.push(reply),
                Err(_) => {
                    // 来源后端超过 `wait` 还没答:有别的后端已选定同一个候选就改用最快的那一个,否则只能继续等它。
                    let fastest = selected_timed
                        .iter()
                        .filter(|(_, reply, _)| {
                            matches!(reply, Some((_, result))
                                if result.code == eng::PinyinCode::Committed as i32)
                        })
                        .min_by_key(|(i, _, took)| (*took, *i))
                        .map(|(i, _, _)| *i);
                    match fastest {
                        Some(i) => {
                            origin = i;
                            promoted = true;
                        }
                        None => selected_timed.push(call.await),
                    }
                }
            }
        }
    }
    drop(origin_call);
    let select_elapsed = select_started.elapsed();
    let select_times: Vec<(usize, Duration)> = selected_timed
        .iter()
        .map(|(i, _, took)| (*i, *took))
        .collect();
    let selected: Vec<(usize, Option<(Link, eng::PinyinResult)>)> = selected_timed
        .into_iter()
        .map(|(i, reply, _)| (i, reply))
        .collect();

    let origin_result = selected
        .iter()
        .find(|(i, _)| *i == origin)
        .and_then(|(_, reply)| reply.as_ref())
        .map(|(_, result)| result.clone());
    let Some(origin_result) = origin_result else {
        return Err(fail(st, Failure::unavailable()));
    };
    if origin_result.code != eng::PinyinCode::Committed as i32 {
        return Err(fail(st, Failure::internal("后端选词没有上屏")));
    }
    let commit_text = origin_result.commit_text.clone();
    let remaining = origin_result.preedit.clone();
    let remaining_letters = letters(&remaining);

    // 与来源后端结果一致的(同样上屏、同样的剩余拼音)已经对齐;其余的要重放。
    let mut good: Vec<(usize, Link, eng::PinyinResult)> = Vec::new();
    let mut realign: Vec<usize> = Vec::new();
    for lane in &lanes {
        let aligned = selected
            .iter()
            .find(|(i, _)| *i == lane.index)
            .and_then(|(_, reply)| {
                reply.as_ref().filter(|(_, result)| {
                    result.code == eng::PinyinCode::Committed as i32
                        && result.commit_text == commit_text
                        && letters(&result.preedit) == remaining_letters
                })
            });
        match aligned {
            Some((link, result)) => good.push((lane.index, *link, result.clone())),
            None => realign.push(lane.index),
        }
    }
    // 次要后端重放剩余拼音要一个字母一个请求。按它自己的耗时估计,在 `wait` 内肯定放不完的,不必白等满 `wait`:
    // 这一路直接退出本段组合(仍在待重置里),下一段组合重新加入。来源后端不会在这里:它一定已经对齐。
    // 改用了更快的一路时(`promoted`)不重放任何一路:被丢下的来源后端还在处理它的选词,这时往同一个会话重放
    // 会和它交错;实测重放回来的一路在紧接着的下一次选词里会返回"组词中"而不是上屏。
    let skipped: Vec<usize> = {
        let health = core.health();
        realign
            .iter()
            .copied()
            .filter(|&i| {
                i != origin
                    && (promoted
                        || health
                            .max_letters(&ids[i], wait)
                            .is_some_and(|max| max < remaining_letters.len()))
            })
            .collect()
    };
    realign.retain(|i| !skipped.contains(i));
    let realign_started = Instant::now();
    let realigned = join_all(realign.iter().map(|&i| {
        let id = &ids[i];
        let remaining = &remaining;
        async move {
            let limit = (i != origin).then_some(wait);
            let started = Instant::now();
            let outcome = within(limit, call_realign(core, id, &session.id, remaining)).await;
            (i, outcome, started.elapsed())
        }
    }))
    .await;
    let realign_elapsed = realign_started.elapsed();
    let realign_times: Vec<(usize, Duration, bool)> = realigned
        .iter()
        .map(|(i, outcome, took)| (*i, *took, outcome.is_some()))
        .collect();
    log_slow_select(
        &ids,
        origin,
        remaining_letters.len(),
        select_started.elapsed(),
        promoted,
        (select_elapsed, &select_times),
        (realign_elapsed, &realign_times),
        &skipped,
    );
    for (i, outcome, _) in realigned {
        match outcome {
            Some(Aligned::Composing(link, result))
                if letters(&result.preedit) == remaining_letters =>
            {
                good.push((i, link, result));
            }
            // 剩余拼音为空:重置成功就算对齐,没有候选要融合。
            Some(Aligned::Clean) if remaining_letters.is_empty() => {
                st.lane_dirty.remove(&ids[i]);
            }
            _ => {}
        }
    }
    good.sort_by_key(|(i, _, _)| *i);
    for (i, _, _) in &good {
        st.lane_dirty.remove(&ids[*i]);
    }

    if remaining_letters.is_empty() {
        clear_composition(st);
    } else if good.is_empty() {
        return Err(fail(st, Failure::unavailable()));
    } else {
        install(st, &ids, good)?;
    }
    sync_needs_reset(st);
    Ok(result_of(
        PinyinOutcome::Committed,
        commit_text,
        st.composition.as_ref(),
    ))
}

// ---------------------------------------------------------------------------
// 组合状态
// ---------------------------------------------------------------------------

/// 用各路的结果建立(或替换)组合。每路必须带候选且页大小一致,否则这一路退出;一路也不剩是内部错误。
/// 预编辑和光标取自第一路(锚定后端)。
fn install(
    st: &mut SessionState,
    ids: &[String],
    good: Vec<(usize, Link, eng::PinyinResult)>,
) -> Result<(), Failure> {
    let mut preedit = None;
    let mut lanes = Vec::new();
    for (i, link, result) in good {
        let Some(list) = result.candidates else {
            st.lane_dirty.insert(ids[i].clone());
            continue;
        };
        if list.page_size as usize != PAGE_SIZE {
            st.lane_dirty.insert(ids[i].clone());
            continue;
        }
        // 引擎的消耗长度按它自己的预编辑计(含撇号);换算成字母数,各后端才可比。
        let plen = result.preedit.len() as u32;
        let consumed: Vec<u32> = normalize_consumed(&list.consumed_lens, list.texts.len(), plen)
            .into_iter()
            .map(|n| letters_before(&result.preedit, n))
            .collect();
        preedit.get_or_insert((result.preedit.clone(), result.cursor));
        lanes.push(Lane {
            index: i,
            id: ids[i].clone(),
            link,
            snapshot: list.snapshot,
            texts: list.texts,
            consumed,
            preedit: result.preedit.clone(),
        });
    }
    let Some((preedit, cursor)) = preedit else {
        return Err(fail(st, Failure::internal("后端有预编辑却没有候选")));
    };
    st.multi = Some(Multi {
        all_ids: ids.to_vec(),
        lanes,
        merged: Vec::new(),
    });
    rebuild(st, preedit, cursor);
    Ok(())
}

/// 按组合里现有各路的候选重新融合,换新快照号、高亮回到第一项。
fn rebuild(st: &mut SessionState, preedit: String, cursor: u32) {
    let Some(multi) = st.multi.as_mut() else {
        return;
    };
    multi.merged = fuse(multi, &preedit, st.context.as_ref());
    let note = note_of(multi);
    let texts: Vec<String> = multi.merged.iter().map(|m| m.text.clone()).collect();
    st.multi_snapshot += 1;
    st.composition = Some(Composition {
        snapshot: st.multi_snapshot,
        preedit,
        cursor,
        texts,
        highlight: 0,
        link: None,
        note: Some(note),
        earlier: Vec::new(),
    });
}

/// 把组合里各路现有的候选融合起来,只保留前 `MERGED_PAGES` 页。`preedit` 取字母数作为整段的长度。
fn fuse(multi: &Multi, preedit: &str, context: Option<&Context>) -> Vec<Merged> {
    let lists: Vec<LaneList> = multi
        .lanes
        .iter()
        .map(|lane| LaneList {
            lane: lane.index,
            weight: 1.0,
            texts: lane.texts.clone(),
            consumed: lane.consumed.clone(),
        })
        .collect();
    let total = preedit.chars().filter(|c| is_pinyin_letter(*c)).count() as u32;
    let mut merged = merge(&lists, total, MERGED_PAGES * PAGE_SIZE);
    // 输入上下文(决策 0022):只在融合之后、同一组内调整顺序;没有上下文时与以前完全一样。
    if let Some(context) = context {
        rerank(&mut merged, context);
    }
    merged
}

/// 融合结果的来源信息:每个候选由哪些引擎给出、各路是否还在参与、首项为什么是它。
fn note_of(multi: &Multi) -> MultiNote {
    let name = |lane: usize| {
        multi
            .all_ids
            .get(lane)
            .cloned()
            .unwrap_or_default()
    };
    let sources = multi
        .merged
        .iter()
        .map(|m| m.sources.iter().map(|s| name(s.lane)).collect())
        .collect();
    let lanes = multi
        .all_ids
        .iter()
        .map(|id| (id.clone(), multi.lanes.iter().any(|l| &l.id == id)))
        .collect();
    MultiNote {
        sources,
        lanes,
        preferred: preferred_reason(multi),
    }
}

/// 首项的缘由。只剩一路时没有"优选"可言:未指定。
/// 首项是锚定引擎(组合里优先级最高的一路)自己的第一项就是 ANCHOR;否则给出它的引擎严格过半是多数一致(CONSENSUS);
/// 再否则是覆盖度优先取代了锚定引擎的第一项,不标。
fn preferred_reason(multi: &Multi) -> pb::PreferredReason {
    let (Some(first), Some(anchor)) = (multi.merged.first(), multi.lanes.iter().min_by_key(|l| l.index)) else {
        return pb::PreferredReason::Unspecified;
    };
    if multi.lanes.len() < 2 {
        return pb::PreferredReason::Unspecified;
    }
    let anchors_own = anchor.texts.first().is_some_and(|t| *t == first.text)
        && anchor.consumed.first() == Some(&first.consumed);
    if anchors_own {
        pb::PreferredReason::Anchor
    } else if first.sources.len() * 2 > multi.lanes.len() {
        pb::PreferredReason::Consensus
    } else {
        // 覆盖度优先(决策 0018):锚定引擎的第一项只吃了前几个字,第一项是别的引擎给出的整句。
        // 协议里还没有对应的缘由,不标。
        pb::PreferredReason::Unspecified
    }
}

/// 检查组合里每一路:连接不是当初那一条、或被标为待重置的,退出。有路退出时重新融合;一路也不剩时丢弃组合。
fn sync_lanes(core: &Core, st: &mut SessionState) -> Result<(), Failure> {
    let Some(multi) = st.multi.as_mut() else {
        return Ok(());
    };
    let mut removed = Vec::new();
    multi.lanes.retain(|lane| {
        let ok = core.gateway.pinyin_link_of(&lane.id) == Some(lane.link)
            && !st.lane_dirty.contains(&lane.id);
        if !ok {
            removed.push(lane.id.clone());
        }
        ok
    });
    if removed.is_empty() {
        return Ok(());
    }
    st.lane_dirty.extend(removed);
    sync_needs_reset(st);
    if st
        .multi
        .as_ref()
        .is_some_and(|multi| multi.lanes.is_empty())
    {
        return Err(fail(st, Failure::unavailable()));
    }
    let (preedit, cursor) = match &st.composition {
        Some(comp) => (comp.preedit.clone(), comp.cursor),
        None => return Ok(()),
    };
    rebuild(st, preedit, cursor);
    Ok(())
}

/// 组合结束(上屏完、取消、清空):没有组合,也没有各路状态。
fn clear_composition(st: &mut SessionState) {
    st.composition = None;
    st.multi = None;
}

/// 失败时的状态处理:会失效的失败丢弃组合,把组合里的各路记为待重置。
fn fail(st: &mut SessionState, failure: Failure) -> Failure {
    if failure.invalidates {
        if let Some(multi) = st.multi.take() {
            st.lane_dirty
                .extend(multi.lanes.into_iter().map(|lane| lane.id));
        }
        pinyin::discard(st);
    }
    failure
}

/// `needs_reset` 在多后端时的含义:还有后端可能持有本会话的组合。
fn sync_needs_reset(st: &mut SessionState) {
    st.needs_reset = !st.lane_dirty.is_empty();
}

/// 新一段组合开始前,把待重置的后端重置掉。成功的从待重置里移除;不可用的留着。
async fn clean_dirty(core: &Core, session: &Session, st: &mut SessionState, wait: Duration) {
    // 淘汰冷却中的路不重置:它多半就是慢,重置一次又是一次等待;冷却到期后才重置并试探。
    // 只在新组合开始前调用(见 `engine_key`),所以这里的列表就是新组合将要用的列表,读一次。
    let all = ids(core);
    let anchor = anchor_candidate(&all, &st.pinyin_prefer);
    let now = Instant::now();
    let dirty: Vec<String> = {
        let health = core.health();
        st.lane_dirty
            .iter()
            .filter(|id| all.contains(id))
            .filter(|id| !matches!(health.status(id), LaneStatus::Benched { until } if now < until))
            .cloned()
            .collect()
    };
    let results = join_all(dirty.iter().map(|id| async move {
        let started = Instant::now();
        let ok = within(Some(wait), async {
            call_reset(core, id, &session.id).await.then_some(())
        })
        .await;
        (ok, started.elapsed())
    }))
    .await;
    // 重置也占着新组合开头的等待:一路连重置都赶不上,和按键落空一样要记账,否则它永远不会被淘汰,
    // 每个组合开头都白等一个期限。锚定(第一个)后端和唯一的一路不淘汰。
    let now = Instant::now();
    let mut health = core.health();
    for (id, (ok, elapsed)) in dirty.iter().zip(results) {
        if ok.is_some() {
            st.lane_dirty.remove(id);
            continue;
        }
        let miss = if elapsed >= wait.mul_f32(0.9) {
            Miss::Timeout { waited: elapsed }
        } else {
            Miss::Error
        };
        // 锚定的是新组合的第一个后端(偏好排在前的那个,见 `anchor_candidate`),唯一的一路不淘汰。
        let protected = all.len() == 1 || anchor.as_deref() == Some(id.as_str());
        let before = health.status(id);
        health.record_miss(id, now, 1, miss, protected);
        if matches!(before, LaneStatus::Active | LaneStatus::Probing)
            && matches!(health.status(id), LaneStatus::Benched { .. })
        {
            eprintln!("多拼音后端:{id} 连续没有赶上,淘汰出队(第 {} 次)", health.evictions(id));
        }
    }
    drop(health);
    sync_needs_reset(st);
}

// ---------------------------------------------------------------------------
// 对单个后端的调用。失败(含超时、连接变化、业务错误)一律返回 `None` / `false`,由调用方记为待重置。
// ---------------------------------------------------------------------------

/// 带时限地等一个调用。`limit` 为 `None` 时只受调用自己的请求超时约束。
pub(super) async fn within<T>(limit: Option<Duration>, call: impl Future<Output = Option<T>>) -> Option<T> {
    match limit {
        None => call.await,
        Some(limit) => tokio::time::timeout(limit, call).await.ok().flatten(),
    }
}

pub(super) async fn call_key(
    core: &Core,
    id: &str,
    session_id: &str,
    vk: u32,
) -> Option<(Link, eng::PinyinResult)> {
    let handle = core.gateway.pinyin_backend(id).ok()?;
    let link = handle.link();
    let mut client = handle.client();
    let request = eng::PinyinKeyRequest {
        session_id: session_id.to_string(),
        key: Some(eng::KeyEvent {
            virtual_key: vk,
            modifiers: None,
        }),
        candidate_page_size: PAGE_SIZE as u32,
        more_keys: Vec::new(),
    };
    let reply = handle
        .call_units(1, client.pinyin_key(request))
        .await
        .ok()?
        .into_inner();
    if core.gateway.pinyin_link_of(id) != Some(link) {
        return None;
    }
    match reply.outcome {
        Some(pinyin_key_response::Outcome::Result(result)) => Some((link, result)),
        _ => None,
    }
}

async fn call_select(
    core: &Core,
    id: &str,
    session_id: &str,
    snapshot: u64,
    index: u32,
    select_key: SelectKey,
) -> Option<(Link, eng::PinyinResult)> {
    let handle = core.gateway.pinyin_backend(id).ok()?;
    let link = handle.link();
    let mut client = handle.client();
    let request = eng::PinyinSelectRequest {
        session_id: session_id.to_string(),
        snapshot,
        index,
        select_key: select_key as i32,
    };
    let reply = handle
        .call(client.pinyin_select(request))
        .await
        .ok()?
        .into_inner();
    if core.gateway.pinyin_link_of(id) != Some(link) {
        return None;
    }
    match reply.outcome {
        Some(pinyin_select_response::Outcome::Result(result)) => Some((link, result)),
        _ => None,
    }
}

pub(super) async fn call_reset(core: &Core, id: &str, session_id: &str) -> bool {
    let Ok(handle) = core.gateway.pinyin_backend(id) else {
        return false;
    };
    let mut client = handle.client();
    let request = eng::PinyinResetRequest {
        session_id: session_id.to_string(),
    };
    match handle.call(client.pinyin_reset(request)).await {
        Ok(reply) => matches!(
            reply.into_inner().outcome,
            Some(pinyin_reset_response::Outcome::Result(_))
        ),
        Err(_) => false,
    }
}

/// 探测一路的连接(GetHealth)。结果不用,作用见 [`prepare`]。
async fn probe(core: &Core, id: &str) -> Option<()> {
    let handle = core.gateway.pinyin_backend(id).ok()?;
    let mut client = handle.client();
    handle
        .call(client.get_health(eng::GetHealthRequest {}))
        .await
        .ok()?;
    Some(())
}

/// 重放的结果。
enum Aligned {
    /// 已重置,没有组合(剩余拼音为空)。
    Clean,
    /// 已重置并重放了剩余拼音。
    Composing(Link, eng::PinyinResult),
}

/// 预编辑里的一个字符是不是拼音字母。`ü` 算字母(按键 `v`):libime 等后端把"女、律"写成 `nü`、`lü`,
/// 只认 ASCII 会让字母数比输入少,这一路被当成丢了字母。
pub(crate) fn is_pinyin_letter(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, 'ü' | 'Ü')
}

/// 预编辑里的拼音字母(小写)。撇号是引擎自己加的音节分隔,不算字母;各后端的分隔写法不同,比较时都去掉。
/// `ü` 还原成输入时的按键 `v`,这样才能和用户敲的字母比较。
pub(super) fn letters(preedit: &str) -> String {
    preedit
        .chars()
        .filter(|c| is_pinyin_letter(*c))
        .map(|c| if matches!(c, 'ü' | 'Ü') { 'v' } else { c.to_ascii_lowercase() })
        .collect()
}

/// 预编辑开头 `len` 个字节里的拼音字母数(`ü` 占两个字节,算一个字母)。
pub(super) fn letters_before(preedit: &str, len: u32) -> u32 {
    preedit
        .char_indices()
        .take_while(|(at, _)| (*at as u32) < len)
        .filter(|(_, c)| is_pinyin_letter(*c))
        .count() as u32
}

/// 让一路对齐到剩余拼音:重置,再把剩余拼音的字母逐个发进去(撇号是分隔,不发,引擎自己重新分音节)。
/// 拼音里有字母和撇号以外的字符(例如已选的汉字)时不能重放,返回 `None`。
async fn call_realign(core: &Core, id: &str, session_id: &str, remaining: &str) -> Option<Aligned> {
    if !remaining
        .bytes()
        .all(|b| b.is_ascii_alphabetic() || b == b'\'')
    {
        return None;
    }
    let remaining = letters(remaining);
    if !call_reset(core, id, session_id).await {
        return None;
    }
    let mut last = None;
    for letter in remaining.bytes() {
        last = Some(call_key(core, id, session_id, letter.to_ascii_uppercase() as u32).await?);
    }
    Some(match last {
        None => Aligned::Clean,
        Some((link, result)) => Aligned::Composing(link, result),
    })
}

// ---------------------------------------------------------------------------
// 读深:按键停顿后在后台逐路整合(决策 0018)
// ---------------------------------------------------------------------------

/// 选词用的快照号是否有效:等于当前的;或是同一段候选更早的快照,且当前在第 1 页(读深整合不改第 1 页)。0 不校验。
fn snapshot_accepted(comp: &Composition, snapshot: u64) -> bool {
    snapshot == 0
        || snapshot == comp.snapshot
        || (comp.page_index() == 0 && comp.earlier.contains(&snapshot))
}

/// 中止正在后台读深的任务(如果有)。
pub(super) fn cancel_deepen(st: &mut SessionState) {
    if let Some(task) = st.deepen.take() {
        task.abort();
    }
}

/// 按键或选词成功之后调用:有组合,且组合里有后端声明了读深,就在后台安排一次读深。按键、选词、重置或释放会中止它。
pub(super) fn schedule_deepen(core: &Arc<Core>, session: &Arc<Session>, st: &mut SessionState) {
    cancel_deepen(st);
    if core.gateway.config().gateway.pinyin_depth_pages < 2 {
        return;
    }
    let (Some(comp), Some(multi)) = (&st.composition, &st.multi) else {
        return;
    };
    if !multi
        .lanes
        .iter()
        .any(|lane| core.gateway.pinyin_depth_declared_by(&lane.id))
    {
        return;
    }
    let task = tokio::spawn(deepen(core.clone(), session.clone(), comp.snapshot));
    st.deepen = Some(task.abort_handle());
}

/// 等用户停下来,再向每个声明了读深的后端要更深的候选。先答的先整合(最快的最优先),不等其余的。
/// 读深失败、超时或过期的那一路保持原来较浅的候选,不退出组合。
async fn deepen(core: Arc<Core>, session: Arc<Session>, snapshot: u64) {
    let gateway = &core.gateway.config().gateway;
    tokio::time::sleep(gateway.pinyin_settle_delay()).await;
    let pages = gateway.pinyin_depth_pages;
    let wait = gateway.pinyin_depth_wait();

    let targets: Vec<(usize, String, Link, u64)> = {
        let st = session.state.lock().await;
        if st.closed {
            return;
        }
        let (Some(comp), Some(multi)) = (&st.composition, &st.multi) else {
            return;
        };
        if comp.snapshot != snapshot {
            return;
        }
        multi
            .lanes
            .iter()
            .filter(|lane| core.gateway.pinyin_depth_declared_by(&lane.id))
            .map(|lane| (lane.index, lane.id.clone(), lane.link, lane.snapshot))
            .collect()
    };

    let core_ref: &Core = &core;
    let session_id = session.id.as_str();
    let mut calls: FuturesUnordered<_> = targets
        .into_iter()
        .map(|(index, id, link, lane_snapshot)| async move {
            let reply = within(
                Some(wait),
                call_candidates(core_ref, &id, session_id, lane_snapshot, pages),
            )
            .await;
            (index, link, reply)
        })
        .collect();
    while let Some((index, link, reply)) = calls.next().await {
        let Some((reply_link, list)) = reply else {
            continue;
        };
        if reply_link != link {
            continue;
        }
        let mut st = session.state.lock().await;
        if st.closed {
            return;
        }
        integrate_deeper(&mut st, snapshot, index, list);
    }
}

/// 把一路读深的结果并入融合候选:第 1 页保持不变(用户可能已经看到、正要选),第 2 页起按新的融合顺序重排。
/// 快照号加一,更早的快照记入 `earlier`,第 1 页上的选词仍然有效。
/// 用户已经翻页(高亮不在第 1 页)、组合已变化或这一路的候选表已不是原来的前缀时,什么也不做。
fn integrate_deeper(st: &mut SessionState, guard: u64, lane_index: usize, list: eng::CandidateList) {
    let Some(comp) = st.composition.as_ref() else {
        return;
    };
    if (comp.snapshot != guard && !comp.earlier.contains(&guard)) || comp.highlight >= PAGE_SIZE {
        return;
    }
    let preedit = comp.preedit.clone();
    let Some(multi) = st.multi.as_mut() else {
        return;
    };
    let Some(lane) = multi.lanes.iter_mut().find(|lane| lane.index == lane_index) else {
        return;
    };
    // 同一张表、更深:前面的候选必须与此前的完全一致,只在后面追加。
    let shallow = lane.texts.len();
    if list.snapshot != lane.snapshot
        || list.texts.len() <= shallow
        || list.texts[..shallow] != lane.texts[..]
    {
        return;
    }
    let plen = lane.preedit.len() as u32;
    lane.consumed = normalize_consumed(&list.consumed_lens, list.texts.len(), plen)
        .into_iter()
        .map(|n| letters_before(&lane.preedit, n))
        .collect();
    lane.texts = list.texts;

    let fresh = fuse(multi, &preedit, st.context.as_ref());
    let old = std::mem::take(&mut multi.merged);
    let same = |a: &Merged, b: &Merged| a.text == b.text && a.consumed == b.consumed;
    // 第 1 页:原来的顺序,来源换成新融合里的(可能多了深页里的引擎)。
    let mut merged: Vec<Merged> = old
        .iter()
        .take(PAGE_SIZE)
        .map(|o| fresh.iter().find(|f| same(f, o)).cloned().unwrap_or_else(|| o.clone()))
        .collect();
    for f in fresh {
        if !merged.iter().any(|m| same(m, &f)) {
            merged.push(f);
        }
    }
    merged.truncate(MERGED_PAGES * PAGE_SIZE);
    multi.merged = merged;

    let note = note_of(multi);
    let texts: Vec<String> = multi.merged.iter().map(|m| m.text.clone()).collect();
    st.multi_snapshot += 1;
    let snapshot = st.multi_snapshot;
    if let Some(comp) = st.composition.as_mut() {
        let previous = comp.snapshot;
        comp.earlier.push(previous);
        comp.snapshot = snapshot;
        comp.texts = texts;
        comp.note = Some(note);
    }
    // 前端开着拼音事件流时,把更新后的当前页推给它(第 1 页内容不变,变的是页数、总数和快照号)。
    if let (Some(tx), Some(comp)) = (&st.pinyin_events, &st.composition) {
        let _ = tx.send(pinyin_event::Event::CandidatesUpdated(
            pb::PinyinCandidatesUpdated {
                page: Some(comp.candidate_page()),
            },
        ));
    }
}

async fn call_candidates(
    core: &Core,
    id: &str,
    session_id: &str,
    snapshot: u64,
    pages: u32,
) -> Option<(Link, eng::CandidateList)> {
    let handle = core.gateway.pinyin_backend(id).ok()?;
    let link = handle.link();
    let mut client = handle.client();
    let request = eng::PinyinCandidatesRequest {
        session_id: session_id.to_string(),
        snapshot,
        pages,
    };
    let reply = handle
        .call(client.pinyin_candidates(request))
        .await
        .ok()?
        .into_inner();
    if core.gateway.pinyin_link_of(id) != Some(link) {
        return None;
    }
    match reply.outcome {
        Some(pinyin_candidates_response::Outcome::Candidates(list)) => Some((link, list)),
        _ => None,
    }
}

#[cfg(test)]
mod prefer_tests {
    use super::{anchor_candidate, choose_lanes};

    fn names(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_anchor_is_the_first_preferred_backend_in_configured_order() {
        let configured = names(&["a", "b", "c"]);
        assert_eq!(anchor_candidate(&configured, &[]).as_deref(), Some("a"));
        // 偏好的顺序不影响锚定,配置的顺序才影响:b 排在 c 前面。
        assert_eq!(anchor_candidate(&configured, &names(&["c", "b"])).as_deref(), Some("b"));
        assert_eq!(anchor_candidate(&[], &[]), None);
    }

    #[test]
    fn no_preference_uses_every_usable_backend() {
        let configured = names(&["a", "b", "c"]);
        assert_eq!(choose_lanes(&configured, &[], |id| id != "b"), [0, 2]);
    }

    #[test]
    fn preference_keeps_configured_order_and_drops_the_others() {
        let configured = names(&["a", "b", "c"]);
        assert_eq!(choose_lanes(&configured, &names(&["c", "a"]), |_| true), [0, 2]);
        assert_eq!(choose_lanes(&configured, &names(&["b"]), |_| true), [1]);
    }

    #[test]
    fn unknown_or_disjoint_preference_is_ignored() {
        let configured = names(&["a", "b"]);
        assert_eq!(choose_lanes(&configured, &names(&["ghost"]), |_| true), [0, 1]);
    }

    #[test]
    fn preferred_backends_all_down_falls_back_to_the_rest() {
        let configured = names(&["a", "b", "c"]);
        assert_eq!(choose_lanes(&configured, &names(&["a"]), |id| id != "a"), [1, 2]);
        assert!(choose_lanes(&configured, &names(&["a"]), |_| false).is_empty());
    }
}

#[cfg(test)]
mod letter_tests {
    use super::{is_pinyin_letter, letters, letters_before};

    #[test]
    fn umlaut_counts_as_a_letter_and_maps_back_to_v() {
        assert!(is_pinyin_letter('ü') && is_pinyin_letter('Ü'));
        assert!(!is_pinyin_letter('\'') && !is_pinyin_letter('女'));
        // 用户敲的是 `nvzi`,libime 的预编辑是 `nü'zi`。
        assert_eq!(letters("nü'zi"), "nvzi");
        assert_eq!(letters("lü'shi"), "lvshi");
        assert_eq!(letters("xian'zai"), "xianzai");
    }

    #[test]
    fn letters_before_counts_umlaut_as_one_letter_despite_two_bytes() {
        // `nü'zi`:n(1 字节) ü(2 字节) '(1) z i;前 4 个字节是 `nü'`,有 2 个字母。
        assert_eq!(letters_before("nü'zi", 4), 2);
        assert_eq!(letters_before("nü'zi", 7), 4);
        assert_eq!(letters_before("nü'zi", 0), 0);
    }
}
