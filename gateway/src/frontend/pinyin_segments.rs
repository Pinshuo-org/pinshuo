//! 流式分段输入的逐段解析(决策 0021 第 7、9、10 条):前端把一段拼音字母交来,Gateway 向各拼音后端要这段的候选,
//! 先到的先推给前端,其余后端到了再融合出更好的。
//!
//! 与同步组合(`pinyin.rs`、`pinyin_multi.rs`)互不相干:不碰会话的组合状态,同一会话不混用。
//!
//! - **请求即返回。** [`resolve`] 校验后登记任务就返回;结果经拼音事件流(`segment_resolved`)送达,所以前端必须先开事件流。
//! - **每个后端一个队列。** 后端一次只持有一个组合(单实例的搜狗、讯飞、豆包尤其如此),所以对同一个后端的任务排队、一次一个。不同后端并行。
//!   队列在 `Core` 里,跨会话共享。
//! - **整段重放。** 默认的做法:重置,把这一段的字母逐个发进去,读最后一次的候选。结果与用户从头输入这一段完全一致,
//!   代价是耗时与段长成正比,每多打一个字母整段又要重放一遍。
//! - **增量追加。** 任务做完后不重置,后端里的组合留着,队列记下"后端现在放着谁的、哪一段的、哪些字母"([`Held`])。
//!   下一个请求若是同一会话同一段、字母恰好是已放字母加上一个后缀,就只发后缀(打字时最常见的末尾追加),耗时与新增字母数成正比。
//!   其余情况(中间插入或删除、换了一段、换了会话、上一次被中止或失败而状态不确定)都退回整段重放,结果不变。
//! - **保留的组合要及时放掉。** 后端被占着会挡住别的会话和语音(`ENGINE_BUSY`),所以保留只在打字期间:空闲 [`IDLE_RELEASE`] 后重置;
//!   段被取消、会话释放时重置;别的会话的任务来用同一个后端时先重置前一个主人;同步拼音按键、选词、重置和语音按下之前,
//!   `service.rs` 先调 [`free_all`] 放掉全部。
//! - **新请求顶掉旧的。** 同一段的更新修订,或 `supersedes` 指名的旧修订,会中止还在排队或执行的旧任务;
//!   `PinyinResolveCancel` 同理。中止发生在任务的 await 点,后端上残留的组合由下一个任务开头的重置清掉。
//! - **慢路淘汰。** 次要后端按 `pinyin_segment_deadline_ms` 限时(含排队),用 [`LaneTracker`](super::lane_health::LaneTracker)
//!   预判:预计赶不上、冷却中的这次不问。锚定后端(第一个有连接的)永远问,等它自己的请求超时。
//! - **快照号。** 整个 Gateway 内单调递增(跨会话、跨段、跨修订),前端只采用比已有结果更高的快照(决策 0018 的约定)。
//! - 日志不含拼音和候选文字。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::stream::{FuturesUnordered, StreamExt};
use pinshuo_proto::client::{self as pb, pinyin_event};
use tokio::sync::Mutex as AsyncMutex;

use super::error::Failure;
use super::lane_health::Miss;
use super::pinyin_merge::{merge, normalize_consumed, LaneList};
use super::pinyin_multi::{choose_lanes, drawn_mask, call_key, call_reset, ids, letters, letters_before, within};
use super::session::{Core, Session};

/// 一段最多多少个字母。
pub(super) const MAX_LETTERS: usize = 64;
/// 一次推送最多带多少个候选。
const MAX_TEXTS: usize = 60;

/// 一个后端的任务队列:一次只做一个任务。
struct LaneQueue {
    turn: AsyncMutex<()>,
    hold: Mutex<HoldState>,
}

/// 后端里保留着的组合:谁的、哪一段、已经放了哪些字母。
struct Held {
    session_id: String,
    segment_id: u64,
    /// 已经确认放进后端的字母(一个键的调用返回之后才计入)。
    letters: String,
    /// 为假:状态不确定(有键在途中被中止、调用失败或结果对不上),下一个任务必须重置后整段重放。
    trusted: bool,
}

struct HoldState {
    held: Option<Held>,
    /// 最后一次动它的时间,空闲计时用。
    last: Instant,
    /// 空闲计时任务是否在跑(每个后端最多一个)。
    timer: bool,
}

/// 一个请求在某个后端上的做法。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    /// 重置后整段重放。
    Replay,
    /// 后端里已有这一段的前 `from` 个字母,只发后面的。
    Append { from: usize },
}

impl Plan {
    /// 要发多少个键。
    fn keys(self, text: &str) -> usize {
        match self {
            Plan::Replay => text.len(),
            Plan::Append { from } => text.len() - from,
        }
    }
}

/// 保留的组合能不能接着用:同一会话同一段、状态可信、新字母是已放字母加上非空后缀。
fn plan_for(held: Option<&Held>, session_id: &str, segment_id: u64, text: &str) -> Plan {
    match held {
        Some(h)
            if h.trusted
                && h.session_id == session_id
                && h.segment_id == segment_id
                && !h.letters.is_empty()
                && text.len() > h.letters.len()
                && text.starts_with(&h.letters) =>
        {
            Plan::Append { from: h.letters.len() }
        }
        _ => Plan::Replay,
    }
}

/// 保留的组合空闲多久后放掉。
const IDLE_RELEASE: Duration = Duration::from_millis(2000);

/// 各后端的队列和快照号。放在 `Core` 里,跨会话共享。
#[derive(Default)]
pub(crate) struct SegmentHub {
    queues: Mutex<HashMap<String, Arc<LaneQueue>>>,
    snapshot: AtomicU64,
    /// 现在有多少个后端保留着组合。0 时 [`free_all`] 什么都不做,同步按键路径几乎没有开销。
    holds: AtomicUsize,
}

impl SegmentHub {
    fn queue(&self, id: &str) -> Arc<LaneQueue> {
        let mut queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
        queues
            .entry(id.to_string())
            .or_insert_with(|| {
                Arc::new(LaneQueue {
                    turn: AsyncMutex::new(()),
                    hold: Mutex::new(HoldState {
                        held: None,
                        last: Instant::now(),
                        timer: false,
                    }),
                })
            })
            .clone()
    }

    fn next_snapshot(&self) -> u64 {
        self.snapshot.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// 改保留状态,并维护 `holds` 计数。
    fn update_hold<R>(&self, queue: &LaneQueue, f: impl FnOnce(&mut HoldState) -> R) -> R {
        let mut state = queue.hold.lock().unwrap_or_else(|e| e.into_inner());
        let before = state.held.is_some();
        let out = f(&mut state);
        match (before, state.held.is_some()) {
            (false, true) => {
                self.holds.fetch_add(1, Ordering::SeqCst);
            }
            (true, false) => {
                self.holds.fetch_sub(1, Ordering::SeqCst);
            }
            _ => {}
        }
        out
    }

    /// 这个请求在这个后端上打算怎么做(只看一眼,不占队列)。
    fn plan(&self, id: &str, session_id: &str, segment_id: u64, text: &str) -> Plan {
        let queue = self.queue(id);
        let state = queue.hold.lock().unwrap_or_else(|e| e.into_inner());
        plan_for(state.held.as_ref(), session_id, segment_id, text)
    }

    fn queues_snapshot(&self) -> Vec<(String, Arc<LaneQueue>)> {
        let queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
        queues.iter().map(|(id, q)| (id.clone(), q.clone())).collect()
    }
}

/// 放掉保留的组合:对符合条件的后端取队列的轮次(等正在做的任务做完),重置前一个主人的会话,清掉记录。
/// `session` 为空表示全部;`segment` 非空时只放那一段的。后端重置失败也清记录(下一个任务开头会再重置)。
async fn free_where(core: &Core, session: Option<&str>, segment: Option<u64>) {
    for (id, queue) in core.segments.queues_snapshot() {
        let matches = |held: &Held| {
            session.is_none_or(|s| held.session_id == s) && segment.is_none_or(|g| held.segment_id == g)
        };
        let wanted = {
            let state = queue.hold.lock().unwrap_or_else(|e| e.into_inner());
            state.held.as_ref().is_some_and(matches)
        };
        if !wanted {
            continue;
        }
        let _turn = queue.turn.lock().await;
        let taken = core.segments.update_hold(&queue, |state| {
            if state.held.as_ref().is_some_and(matches) {
                state.held.take()
            } else {
                None
            }
        });
        if let Some(held) = taken {
            call_reset(core, &id, &held.session_id).await;
        }
    }
}

/// 放掉全部后端上保留的组合。同步拼音按键、选词、重置和语音按下之前调用:它们要用后端,不能被保留的组合挡住。
pub(super) async fn free_all(core: &Core) {
    if core.segments.holds.load(Ordering::SeqCst) == 0 {
        return;
    }
    free_where(core, None, None).await;
}

/// 放掉一个会话的(可只放某一段的)组合:段被取消、会话释放时。
pub(super) async fn free_session(core: &Core, session_id: &str, segment: Option<u64>) {
    if core.segments.holds.load(Ordering::SeqCst) == 0 {
        return;
    }
    free_where(core, Some(session_id), segment).await;
}

/// 起空闲计时(每个后端最多一个):空闲满 [`IDLE_RELEASE`] 就放掉保留的组合。
fn arm_idle_timer(core: &Arc<Core>, id: &str, queue: &Arc<LaneQueue>) {
    let start = core.segments.update_hold(queue, |state| {
        if state.timer || state.held.is_none() {
            false
        } else {
            state.timer = true;
            true
        }
    });
    if !start {
        return;
    }
    let core = core.clone();
    let queue = queue.clone();
    let id = id.to_string();
    tokio::spawn(async move {
        loop {
            let wait = {
                let mut state = queue.hold.lock().unwrap_or_else(|e| e.into_inner());
                if state.held.is_none() {
                    state.timer = false;
                    return;
                }
                IDLE_RELEASE.saturating_sub(state.last.elapsed())
            };
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
                continue;
            }
            let _turn = queue.turn.lock().await;
            let taken = core.segments.update_hold(&queue, |state| {
                if state.last.elapsed() < IDLE_RELEASE {
                    return None; // 排队等轮次时又有任务用过它
                }
                state.timer = false;
                state.held.take()
            });
            match taken {
                Some(held) => {
                    call_reset(&core, &id, &held.session_id).await;
                    return;
                }
                None => {
                    let still = queue.hold.lock().unwrap_or_else(|e| e.into_inner()).held.is_some();
                    if !still {
                        queue.hold.lock().unwrap_or_else(|e| e.into_inner()).timer = false;
                        return;
                    }
                }
            }
        }
    });
}

/// 一个进行中的解析任务。
pub(crate) struct Job {
    revision: u64,
    handle: tokio::task::AbortHandle,
}

/// 中止会话里全部进行中的解析任务(重置、释放时)。
pub(super) fn cancel_all(jobs: &mut HashMap<u64, Job>) {
    for (_, job) in jobs.drain() {
        job.handle.abort();
    }
}

/// 请求解析一段。校验后登记任务就返回。
pub(super) async fn resolve(
    core: &Arc<Core>,
    session: &Arc<Session>,
    segment_id: u64,
    revision: u64,
    letters_in: &str,
    supersedes: u64,
    prefer: Vec<String>,
) -> Result<(), Failure> {
    if letters_in.is_empty()
        || letters_in.len() > MAX_LETTERS
        || !letters_in.bytes().all(|b| b.is_ascii_alphabetic())
    {
        return Err(Failure::invalid_request(
            "段的字母只能是 a 到 z,长度 1 到 64",
        ));
    }
    if revision == 0 {
        return Err(Failure::invalid_request("修订号从 1 开始"));
    }
    if ids(core).is_empty() {
        return Err(Failure::unavailable());
    }
    let letters_in = letters_in.to_ascii_lowercase();

    let mut st = session.state.lock().await;
    if st.closed {
        return Err(Failure::unknown_session());
    }
    let Some(events) = st.pinyin_events.clone().filter(|tx| !tx.is_closed()) else {
        return Err(Failure::invalid_request("分段输入需要先打开拼音事件流"));
    };
    if let Some(job) = st.segment_jobs.get(&segment_id) {
        if job.revision >= revision {
            return Ok(()); // 更新的(或同一个)请求已在处理
        }
        job.handle.abort();
    }
    if supersedes != 0 {
        if let Some(job) = st.segment_jobs.get(&segment_id) {
            if job.revision == supersedes {
                job.handle.abort();
            }
        }
    }
    let handle = tokio::spawn(run_job(
        core.clone(),
        session.clone(),
        events,
        segment_id,
        revision,
        letters_in,
        prefer,
    ))
    .abort_handle();
    st.segment_jobs.insert(segment_id, Job { revision, handle });
    Ok(())
}

/// 取消一段的某个修订的请求(它还没完成就中止)。没有这个请求也算成功。
pub(super) async fn cancel(
    core: &Arc<Core>,
    session: &Session,
    segment_id: u64,
    revision: u64,
) -> Result<(), Failure> {
    let mut st = session.state.lock().await;
    if st.closed {
        return Err(Failure::unknown_session());
    }
    // 有更新的修订在跑,这次取消不管它。否则中止还在跑的(如果有),并放掉这一段在各后端里保留的组合:
    // 已经解析完的段任务早就不在表里了,组合却还留着,所以没有任务也要放。
    if st.segment_jobs.get(&segment_id).is_some_and(|job| job.revision > revision) {
        return Ok(());
    }
    if let Some(job) = st.segment_jobs.remove(&segment_id) {
        job.handle.abort();
    }
    // 放掉要等各后端的队列,后台做,不让取消等。
    let core = core.clone();
    let session_id = session.id.clone();
    tokio::spawn(async move { free_session(&core, &session_id, Some(segment_id)).await });
    Ok(())
}

/// 一路的结果:全表候选的文字和每个候选消耗的字母数,以及占着后端的时间(不含排队)。
struct LaneAnswer {
    texts: Vec<String>,
    consumed: Vec<u32>,
    worked: Duration,
    /// 这一路实际发了多少个键(增量时比段长少)。
    keys: usize,
}

/// 任务的主体:各路并行,先答的先推,最后一路到了(或放弃了)推最后一次。
async fn run_job(
    core: Arc<Core>,
    session: Arc<Session>,
    events: tokio::sync::mpsc::UnboundedSender<pinyin_event::Event>,
    segment_id: u64,
    revision: u64,
    text: String,
    prefer: Vec<String>,
) {
    let all = ids(&core);
    let deadline = core.gateway.config().gateway.pinyin_segment_deadline();
    let total = text.len() as u32;
    let linked: Vec<usize> = choose_lanes(&all, &prefer, |id| core.gateway.pinyin_link_of(id).is_some());
    let anchor = linked.first().copied();
    // 被偏好关掉的后端不画给前端(`drawn_mask`);下标与 `all` 对齐。
    let drawn = drawn_mask(&all, &prefer, &linked);

    // 每一路要发多少个键:保留着这一段前缀的后端只发新增的字母,其余整段重放。预判和计时都按它算。
    let keys: Vec<usize> = all
        .iter()
        .map(|id| {
            core.segments
                .plan(id, &session.id, segment_id, &text)
                .keys(&text)
        })
        .collect();

    let now = Instant::now();
    let asked: Vec<usize> = {
        let mut health = core.health();
        linked
            .iter()
            .copied()
            .filter(|&i| {
                Some(i) == anchor || health.admit(&all[i], now, keys[i], deadline, false).sends()
            })
            .collect()
    };
    let mut lanes: Vec<pb::PinyinLane> = all
        .iter()
        .map(|id| pb::PinyinLane {
            engine_id: id.clone(),
            state: pb::PinyinLaneState::Dropped as i32,
        })
        .collect();

    let all_list: &[String] = &all;
    let mut running: FuturesUnordered<_> = asked
        .iter()
        .map(|&i| {
            let core = &core;
            let session_id = session.id.as_str();
            let text = text.as_str();
            async move {
                let started = Instant::now();
                let limit = (Some(i) != anchor).then_some(deadline);
                let answer =
                    within(limit, lane_work(core, &all_list[i], session_id, segment_id, text)).await;
                (i, answer, started.elapsed())
            }
        })
        .collect();

    let mut lists: Vec<LaneList> = Vec::new();
    let mut sent = false;
    while let Some((i, answer, elapsed)) = running.next().await {
        record(
            &core,
            &all_list[i],
            answer.as_ref().map_or(keys[i], |a| a.keys),
            deadline,
            answer.as_ref(),
            elapsed,
            Some(i) == anchor,
        );
        if let Some(answer) = answer {
            lanes[i].state = pb::PinyinLaneState::Active as i32;
            lists.push(LaneList {
                lane: i,
                weight: 1.0,
                texts: answer.texts,
                consumed: answer.consumed,
            });
        }
        let done = running.is_empty();
        // 没有新候选的中间状态不推;最后一次一定推(没有候选时 texts 为空)。
        if done || lanes[i].state == pb::PinyinLaneState::Active as i32 {
            emit(
                &core, &events, segment_id, revision, &lists, &lanes, &drawn, total, done,
            );
            sent = true;
        }
    }
    if !sent {
        emit(
            &core, &events, segment_id, revision, &lists, &lanes, &drawn, total, true,
        );
    }

    let mut st = session.state.lock().await;
    if st
        .segment_jobs
        .get(&segment_id)
        .is_some_and(|job| job.revision == revision)
    {
        st.segment_jobs.remove(&segment_id);
    }
}

/// 向一个后端要这一段的候选:排队,然后增量追加或整段重放,读最后一次的候选。
/// 只留整段对得上的候选。任何一步失败(含预编辑和字母对不上)返回 `None`,后端上的状态记为不确定,下一个任务会重置。
/// 做完不重置:组合留在后端里给下一次追加用,空闲、取消、释放或别人要用时由 [`free_where`] 放掉。
async fn lane_work(
    core: &Arc<Core>,
    id: &str,
    session_id: &str,
    segment_id: u64,
    text: &str,
) -> Option<LaneAnswer> {
    let queue = core.segments.queue(id);
    let _turn = queue.turn.lock().await;
    let started = Instant::now();

    // 在轮次内再定一次:排队期间前一个任务可能改了保留状态。
    let plan = core.segments.update_hold(&queue, |state| {
        state.last = Instant::now();
        plan_for(state.held.as_ref(), session_id, segment_id, text)
    });
    let sent_from = match plan {
        Plan::Append { from } => from,
        Plan::Replay => {
            // 先放掉别的会话留在后端里的组合(重置只认自己的会话 id),再清自己的。
            let previous = core.segments.update_hold(&queue, |state| {
                let previous = state.held.take();
                state.held = Some(Held {
                    session_id: session_id.to_string(),
                    segment_id,
                    letters: String::new(),
                    trusted: false,
                });
                previous
            });
            if let Some(previous) = previous.filter(|p| p.session_id != session_id) {
                call_reset(core, id, &previous.session_id).await;
            }
            if !call_reset(core, id, session_id).await {
                return None;
            }
            0
        }
    };
    let keys = text.len() - sent_from;
    // 从这里起后端里可能有组合:不管后面成不成功,空闲了都要放掉。
    arm_idle_timer(core, id, &queue);

    let mut last = None;
    for c in text[sent_from..].chars() {
        // 键在途中:状态不确定。调用返回后才把这个字母记进已放的字母。
        core.segments.update_hold(&queue, |state| {
            if let Some(held) = state.held.as_mut() {
                held.trusted = false;
            }
        });
        let (_, result) = call_key(core, id, session_id, c.to_ascii_uppercase() as u32).await?;
        core.segments.update_hold(&queue, |state| {
            state.last = Instant::now();
            if let Some(held) = state.held.as_mut() {
                held.letters.push(c);
                held.trusted = true;
            }
        });
        last = Some(result);
    }
    let result = last?;
    if letters(&result.preedit) != text {
        // 后端悄悄丢了字母(超过它自己的上限)或预编辑不对:不再信这个状态。
        core.segments.update_hold(&queue, |state| {
            if let Some(held) = state.held.as_mut() {
                held.trusted = false;
            }
        });
        return None;
    }
    let list = result.candidates?;
    let plen = result.preedit.len() as u32;
    let consumed: Vec<u32> = normalize_consumed(&list.consumed_lens, list.texts.len(), plen)
        .into_iter()
        .map(|n| letters_before(&result.preedit, n))
        .collect();
    let worked = started.elapsed();
    // 只吃前缀的候选也留下,带着消耗的字母数交给前端(决策 0047);融合时整段候选排在前面。
    let (texts, consumed): (Vec<String>, Vec<u32>) = list
        .texts
        .into_iter()
        .zip(consumed)
        .filter(|(text, n)| !text.is_empty() && *n >= 1)
        .unzip();
    Some(LaneAnswer {
        texts,
        consumed,
        worked,
        keys,
    })
}

/// 把一路的结果记进健康记录。没答上的:等满期限的算超时,否则算出错。锚定后端不淘汰。
fn record(
    core: &Core,
    id: &str,
    letters: usize,
    deadline: Duration,
    answer: Option<&LaneAnswer>,
    elapsed: Duration,
    protected: bool,
) {
    let now = Instant::now();
    let mut health = core.health();
    match answer {
        Some(answer) => health.record_ok(id, now, letters, answer.worked),
        None => {
            let miss = if elapsed >= deadline.mul_f32(0.9) {
                Miss::Timeout { waited: elapsed }
            } else {
                Miss::Error
            };
            health.record_miss(id, now, letters, miss, protected);
        }
    }
}

/// 融合现有各路的候选并推一次。
#[allow(clippy::too_many_arguments)]
fn emit(
    core: &Core,
    events: &tokio::sync::mpsc::UnboundedSender<pinyin_event::Event>,
    segment_id: u64,
    revision: u64,
    lists: &[LaneList],
    lanes: &[pb::PinyinLane],
    drawn: &[bool],
    total: u32,
    done: bool,
) {
    let mut ordered: Vec<LaneList> = lists.to_vec();
    ordered.sort_by_key(|list| list.lane);
    let merged = merge(&ordered, total, MAX_TEXTS);
    let consumed: Vec<u32> = merged.iter().map(|m| m.consumed).collect();
    let texts: Vec<String> = merged.into_iter().map(|m| m.text).collect();
    let _ = events.send(pinyin_event::Event::SegmentResolved(
        pb::PinyinSegmentResolved {
            segment_id,
            revision,
            snapshot: core.segments.next_snapshot(),
            texts,
            consumed,
            lanes: lanes
                .iter()
                .zip(drawn)
                .filter(|(_, drawn)| **drawn)
                .map(|(lane, _)| lane.clone())
                .collect(),
            done,
        },
    ));
}
