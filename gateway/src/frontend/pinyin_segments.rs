//! 流式分段输入的逐段解析(决策 0021 第 7、9、10 条):前端把一段拼音字母交来,Gateway 向各拼音后端要这段的候选,
//! 先到的先推给前端,其余后端到了再融合出更好的。
//!
//! 与同步组合(`pinyin.rs`、`pinyin_multi.rs`)互不相干:不碰会话的组合状态,同一会话不混用。
//!
//! - **请求即返回。** [`resolve`] 校验后登记任务就返回;结果经拼音事件流(`segment_resolved`)送达,所以前端必须先开事件流。
//! - **每个后端一个队列。** 后端一次只持有一个组合(单实例的搜狗、讯飞、豆包尤其如此),所以对同一个后端的任务排队、一次一个:
//!   重置,把这一段的字母逐个发进去,读最后一次的候选,再重置(清掉自己的组合,不挡别的会话)。不同后端并行。队列在 `Core` 里,跨会话共享。
//! - **新请求顶掉旧的。** 同一段的更新修订,或 `supersedes` 指名的旧修订,会中止还在排队或执行的旧任务;
//!   `PinyinResolveCancel` 同理。中止发生在任务的 await 点,后端上残留的组合由下一个任务开头的重置清掉。
//! - **慢路淘汰。** 次要后端按 `pinyin_segment_deadline_ms` 限时(含排队),用 [`LaneTracker`](super::lane_health::LaneTracker)
//!   预判:预计赶不上、冷却中的这次不问。锚定后端(第一个有连接的)永远问,等它自己的请求超时。
//! - **快照号。** 整个 Gateway 内单调递增(跨会话、跨段、跨修订),前端只采用比已有结果更高的快照(决策 0018 的约定)。
//! - 日志不含拼音和候选文字。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::stream::{FuturesUnordered, StreamExt};
use pinshuo_proto::client::{self as pb, pinyin_event};
use tokio::sync::Mutex as AsyncMutex;

use super::error::Failure;
use super::lane_health::Miss;
use super::pinyin_merge::{merge, normalize_consumed, LaneList};
use super::pinyin_multi::{choose_lanes, call_key, call_reset, ids, letters, letters_before, within};
use super::session::{Core, Session};

/// 一段最多多少个字母。
pub(super) const MAX_LETTERS: usize = 64;
/// 一次推送最多带多少个候选。
const MAX_TEXTS: usize = 60;

/// 一个后端的任务队列:一次只做一个任务。
struct LaneQueue {
    turn: AsyncMutex<()>,
}

/// 各后端的队列和快照号。放在 `Core` 里,跨会话共享。
#[derive(Default)]
pub(crate) struct SegmentHub {
    queues: Mutex<HashMap<String, Arc<LaneQueue>>>,
    snapshot: AtomicU64,
}

impl SegmentHub {
    fn queue(&self, id: &str) -> Arc<LaneQueue> {
        let mut queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
        queues
            .entry(id.to_string())
            .or_insert_with(|| {
                Arc::new(LaneQueue {
                    turn: AsyncMutex::new(()),
                })
            })
            .clone()
    }

    fn next_snapshot(&self) -> u64 {
        self.snapshot.fetch_add(1, Ordering::SeqCst) + 1
    }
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
    session: &Session,
    segment_id: u64,
    revision: u64,
) -> Result<(), Failure> {
    let mut st = session.state.lock().await;
    if st.closed {
        return Err(Failure::unknown_session());
    }
    if st
        .segment_jobs
        .get(&segment_id)
        .is_some_and(|job| job.revision <= revision)
    {
        if let Some(job) = st.segment_jobs.remove(&segment_id) {
            job.handle.abort();
        }
    }
    Ok(())
}

/// 一路的结果:全表候选的文字和每个候选消耗的字母数,以及占着后端的时间(不含排队)。
struct LaneAnswer {
    texts: Vec<String>,
    consumed: Vec<u32>,
    worked: Duration,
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
    let count = text.len();
    let total = count as u32;
    let linked: Vec<usize> = choose_lanes(all, &prefer, |id| core.gateway.pinyin_link_of(id).is_some());
    let anchor = linked.first().copied();

    let now = Instant::now();
    let asked: Vec<usize> = {
        let mut health = core.health();
        linked
            .iter()
            .copied()
            .filter(|&i| {
                Some(i) == anchor || health.admit(&all[i], now, count, deadline, false).sends()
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

    let mut running: FuturesUnordered<_> = asked
        .iter()
        .map(|&i| {
            let core = &core;
            let session_id = session.id.as_str();
            let text = text.as_str();
            async move {
                let started = Instant::now();
                let limit = (Some(i) != anchor).then_some(deadline);
                let answer = within(limit, lane_work(core, &all[i], session_id, text)).await;
                (i, answer, started.elapsed())
            }
        })
        .collect();

    let mut lists: Vec<LaneList> = Vec::new();
    let mut sent = false;
    while let Some((i, answer, elapsed)) = running.next().await {
        record(
            &core,
            &all[i],
            count,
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
                &core, &events, segment_id, revision, &lists, &lanes, total, done,
            );
            sent = true;
        }
    }
    if !sent {
        emit(
            &core, &events, segment_id, revision, &lists, &lanes, total, true,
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

/// 向一个后端要这一段的候选:排队、重置、逐个字母发键、读最后一次的候选。
/// 只留整段对得上的候选。任何一步失败(含预编辑和字母对不上)返回 `None`。
async fn lane_work(core: &Core, id: &str, session_id: &str, text: &str) -> Option<LaneAnswer> {
    let queue = core.segments.queue(id);
    let _turn = queue.turn.lock().await;
    let started = Instant::now();

    if !call_reset(core, id, session_id).await {
        return None;
    }
    let mut last = None;
    for c in text.chars() {
        let (_, result) = call_key(core, id, session_id, c.to_ascii_uppercase() as u32).await?;
        last = Some(result);
    }
    let result = last?;
    if letters(&result.preedit) != text {
        return None;
    }
    let list = result.candidates?;
    let plen = result.preedit.len() as u32;
    let consumed: Vec<u32> = normalize_consumed(&list.consumed_lens, list.texts.len(), plen)
        .into_iter()
        .map(|n| letters_before(&result.preedit, n))
        .collect();
    let worked = started.elapsed();
    let full = text.len() as u32;
    // 每个任务都把自己的组合清掉:后端一次只持有一个组合,下一个任务可能属于别的会话(重置只认自己的会话 id),
    // 不清就会挡住它(ENGINE_BUSY),任务全做完之后也别让单实例的后端一直占着。尽力而为。
    let _ = call_reset(core, id, session_id).await;
    let (texts, consumed): (Vec<String>, Vec<u32>) = list
        .texts
        .into_iter()
        .zip(consumed)
        .filter(|(text, n)| !text.is_empty() && *n == full)
        .unzip();
    Some(LaneAnswer {
        texts,
        consumed,
        worked,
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
    total: u32,
    done: bool,
) {
    let mut ordered: Vec<LaneList> = lists.to_vec();
    ordered.sort_by_key(|list| list.lane);
    let texts: Vec<String> = merge(&ordered, total, MAX_TEXTS)
        .into_iter()
        .map(|merged| merged.text)
        .collect();
    let _ = events.send(pinyin_event::Event::SegmentResolved(
        pb::PinyinSegmentResolved {
            segment_id,
            revision,
            snapshot: core.segments.next_snapshot(),
            texts,
            lanes: lanes.to_vec(),
            done,
        },
    ));
}
