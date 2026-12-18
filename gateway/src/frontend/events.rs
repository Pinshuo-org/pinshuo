//! 事件流:每个会话有两条互相独立的服务端流。
//!
//! - SessionEvents(本文件前半):语音和能力状态。不带任何拼音事件。
//! - PinyinEvents(本文件后半,`attach_pinyin`):拼音自己的推送,即候选后台整合后的更新和组合丢弃。
//!   只用拼音的前端只开 PinyinEvents,只用语音的前端只开 SessionEvents。
//!
//! SessionEvents:
//! - 开流时先推一次全部能力的状态(拼音、语音各一条);之后只推与上一次推送不同的状态。
//! - 每个事件带单调递增的 `seq`,同一条流内从 1 开始。
//! - 会话释放(CloseSession、前端连接断开、服务关闭)时流结束。
//! - 同一会话再次调用 SessionEvents 时,新流替换旧流,旧流随之结束。
//! - 未知或已关闭的会话:流里只推一个 `speech_error`(UNKNOWN_SESSION),然后结束(这条流没有通用错误分支)。
//!
//! 语音(G3):语音阶段、草稿、最终结果、无语音和语音错误经会话的事件通道(`SessionState.events`)送入,
//! 由这里原样加上 seq 推出。语音段的连接丢失同样由这里检查:每次能力快照变化时调用
//! [`speech::sync_link`],段丢失时它经收尾结束段,把 speech_error 和 ENDED 送入通道,随后按序推出。
//! 客户端断开事件流(不是释放会话)时,[`speech::stream_closed`] 结束进行中的段并取消后端会话
//! (没有接收方的段无法完成)。
//!
//! PinyinEvents 的约定:每个事件带 `seq`;开流不推初始事件;拼音组合因后端断开、换代或不可用而丢弃时推送
//! `composition_lost`(同一次丢失只推一次,见 `pinyin` 模块);未知会话推一个 `error` 后结束。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pinshuo_proto::client::{
    pinyin_event, session_event, CapabilityStatus, ExportStatus, PinyinEvent, SessionEvent, StatusOverview,
};
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;
use tonic::Status;

use crate::export::ExportStats;
use crate::Snapshot;

use super::error::Failure;
use super::pinyin::{sync_link, take_notice};
use super::session::{Core, Session};
use super::speech;

/// 事件流的输出缓冲。
const OUT_QUEUE: usize = 32;

/// 导出缓冲占用的刷新间隔。
const EXPORT_REFRESH: Duration = Duration::from_secs(5);

pub(crate) type EventStream = ReceiverStream<Result<SessionEvent, Status>>;
pub(crate) type PinyinEventStream = ReceiverStream<Result<PinyinEvent, Status>>;
pub(crate) type StatusStream = ReceiverStream<Result<StatusOverview, Status>>;

/// 状态监视流(WatchStatus):不需要会话。开流先推一次完整状态,之后每次与上一次推送不同时再推一次完整状态。
/// 客户端离开(接收端已丢弃)或 Gateway 已不存在时结束。快照的变化可能被 watch 合并,所以只保证最终状态一致。
pub(crate) fn watch_status(core: &Arc<Core>) -> StatusStream {
    let (out_tx, out_rx) = mpsc::channel(OUT_QUEUE);
    let mut watch = core.gateway.subscribe();
    let mut closing = core.closing();
    let core = core.clone();
    tokio::spawn(async move {
        let mut sent: Option<StatusOverview> = None;
        // 开了导出才有定时刷新:缓冲占用不经过后端状态的 watch,要自己隔一段时间看一次;和后端调用统计同一个节拍。
        let mut refresh = core.export.is_some().then(|| {
            let mut tick = tokio::time::interval(EXPORT_REFRESH);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick
        });
        loop {
            let mut overview = watch.borrow_and_update().to_overview();
            overview.export = core.export.as_ref().map(|buffer| export_status(&buffer.status(Instant::now())));
            if sent.as_ref() != Some(&overview) {
                sent = Some(overview.clone());
                if out_tx.send(Ok(overview)).await.is_err() {
                    return;
                }
            }
            tokio::select! {
                changed = watch.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                _ = async { refresh.as_mut().expect("只在开了导出时轮到").tick().await }, if refresh.is_some() => {}
                _ = closing.wait_for(|closing| *closing) => return,
                _ = out_tx.closed() => return,
            }
        }
    });
    ReceiverStream::new(out_rx)
}

/// 导出缓冲的占用转成状态里的 `ExportStatus`。字节数取整到 1 KiB,省得每条事件都让状态变一次。
fn export_status(stats: &ExportStats) -> ExportStatus {
    let kib = |bytes: usize| (bytes as u64).div_ceil(1024) * 1024;
    ExportStatus {
        buffered_events: u32::try_from(stats.buffered_events).unwrap_or(u32::MAX),
        capacity_events: u32::try_from(stats.capacity_events).unwrap_or(u32::MAX),
        buffered_bytes: kib(stats.buffered_bytes),
        capacity_bytes: stats.capacity_bytes as u64,
        total_events: stats.total_events,
        dropped_total: stats.dropped_total,
        collector_seen: stats.collector_seen,
        collector_active: stats.collector_active,
    }
}

/// 为会话开一条事件流。调用方已确认会话存在且未释放。
pub(crate) async fn attach(
    core: &Arc<Core>,
    session: &Arc<Session>,
) -> Result<EventStream, Failure> {
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    {
        let mut st = session.state.lock().await;
        if st.closed {
            return Err(Failure::unknown_session());
        }
        // 替换旧流:旧的发送端被丢弃,旧流的接收端得到 None 并结束。
        st.events = Some(event_tx);
    }
    let (out_tx, out_rx) = mpsc::channel(OUT_QUEUE);
    tokio::spawn(pump(
        core.clone(),
        session.clone(),
        core.gateway.subscribe(),
        event_rx,
        out_tx,
    ));
    Ok(ReceiverStream::new(out_rx))
}

/// 未知或已关闭的会话:只推一个 UNKNOWN_SESSION 的 speech_error 然后结束。
pub(crate) fn rejected(failure: Failure) -> EventStream {
    let (tx, rx) = mpsc::channel(1);
    let event = SessionEvent {
        seq: 1,
        event: Some(session_event::Event::SpeechError(failure.to_proto())),
    };
    // 缓冲为 1 且只发一条,不会满;发送端随后丢弃,流结束。
    let _ = tx.try_send(Ok(event));
    ReceiverStream::new(rx)
}

/// 把状态变化和语音事件合成一条有序的流。
///
/// 每次状态快照变化(以及开流时)都会检查语音段是否已经不属于当前连接。快照的变化可能被 watch 合并,
/// 所以这里比较的是语音段记下的连接,而不是依赖看到了哪一次中间状态。
///
/// 客户端离开(它的接收端已丢弃)时,语音段随之结束(见 [`speech::stream_closed`])。
/// 会话释放或事件流被新流替换时不做这件事:前者已经释放了语音,后者的新流接管段。
async fn pump(
    core: Arc<Core>,
    session: Arc<Session>,
    watch: watch::Receiver<Snapshot>,
    events: mpsc::UnboundedReceiver<session_event::Event>,
    out: mpsc::Sender<Result<SessionEvent, Status>>,
) {
    let client_left = run(&core, &session, watch, events, &out).await;
    if client_left {
        speech::stream_closed(&core, &session).await;
    }
}

/// 流的主循环。返回 true 表示客户端已经离开。`events` 在返回时丢弃,之后会话的 `events` 不再是开着的。
async fn run(
    core: &Core,
    session: &Session,
    mut watch: watch::Receiver<Snapshot>,
    mut events: mpsc::UnboundedReceiver<session_event::Event>,
    out: &mpsc::Sender<Result<SessionEvent, Status>>,
) -> bool {
    let mut seq: u64 = 0;
    // 上一次推送的每种能力的状态。初始为空,所以开流时全部能力都会推送一次。
    let mut sent: BTreeMap<i32, CapabilityStatus> = BTreeMap::new();

    let snapshot = watch.borrow_and_update().clone();
    if !send_changed_statuses(&snapshot, &mut sent, &mut seq, out).await {
        return true;
    }
    sync_speech(core, session).await;
    loop {
        tokio::select! {
            changed = watch.changed() => {
                // 发送端已丢弃:Gateway 已经不存在,流结束。
                if changed.is_err() {
                    return false;
                }
                let snapshot = watch.borrow_and_update().clone();
                if !send_changed_statuses(&snapshot, &mut sent, &mut seq, out).await {
                    return true;
                }
                sync_speech(core, session).await;
            }
            event = events.recv() => {
                // 会话释放时发送端被丢弃,或被新流替换:流结束,不是客户端离开。
                let Some(event) = event else { return false };
                seq += 1;
                if out.send(Ok(SessionEvent { seq, event: Some(event) })).await.is_err() {
                    return true;
                }
            }
            // 客户端断开了这条流(接收端已丢弃)。
            _ = out.closed() => return true,
        }
    }
}

/// 检查语音段是否已丢失(与当前连接不一致)。语音段丢失经收尾结束,其 speech_error 和 ENDED
/// 经事件通道送出(由 pump 的事件分支加序号)。会话已释放时什么也不做。拼音组合的丢失不在这里:那是 PinyinEvents 的事。
async fn sync_speech(core: &Core, session: &Session) {
    let mut st = session.state.lock().await;
    if st.closed {
        return;
    }
    let current = speech::current_link(core, &st);
    speech::sync_link(core, session, &mut st, current).await;
}

/// 推送与上一次不同的能力状态。返回 false 表示客户端已经离开。
async fn send_changed_statuses(
    snapshot: &Snapshot,
    sent: &mut BTreeMap<i32, CapabilityStatus>,
    seq: &mut u64,
    out: &mpsc::Sender<Result<SessionEvent, Status>>,
) -> bool {
    for status in &snapshot.capabilities {
        let proto = status.to_client_proto();
        if sent.get(&proto.capability) == Some(&proto) {
            continue;
        }
        sent.insert(proto.capability, proto.clone());
        *seq += 1;
        let event = SessionEvent {
            seq: *seq,
            event: Some(session_event::Event::Status(proto)),
        };
        if out.send(Ok(event)).await.is_err() {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// 拼音事件流 PinyinEvents:与语音的 SessionEvents 分开
// ---------------------------------------------------------------------------

/// 为会话开一条拼音事件流。调用方已确认会话存在且未释放。新流替换旧流。
///
/// 流里只有拼音的推送:组合丢弃(`composition_lost`)和候选后台整合后的更新(`candidates_updated`)。
/// 不推能力状态(那是 SessionEvents 和 WatchStatus 的事),也不涉及语音,所以只用拼音的前端不必开语音流。
pub(crate) async fn attach_pinyin(
    core: &Arc<Core>,
    session: &Arc<Session>,
) -> Result<PinyinEventStream, Failure> {
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    {
        let mut st = session.state.lock().await;
        if st.closed {
            return Err(Failure::unknown_session());
        }
        st.pinyin_events = Some(event_tx);
    }
    let (out_tx, out_rx) = mpsc::channel(OUT_QUEUE);
    tokio::spawn(pinyin_run(
        core.clone(),
        session.clone(),
        core.gateway.subscribe(),
        event_rx,
        out_tx,
    ));
    Ok(ReceiverStream::new(out_rx))
}

/// 未知或已关闭的会话:只推一个 UNKNOWN_SESSION 的 `error` 然后结束。
pub(crate) fn rejected_pinyin(failure: Failure) -> PinyinEventStream {
    let (tx, rx) = mpsc::channel(1);
    let event = PinyinEvent {
        seq: 1,
        event: Some(pinyin_event::Event::Error(failure.to_proto())),
    };
    let _ = tx.try_send(Ok(event));
    ReceiverStream::new(rx)
}

/// 拼音事件流的主循环:开流时和每次状态快照变化时检查组合是否已丢失(与 SessionEvents 的检查同一套),
/// 其余事件经会话的拼音事件通道送入,这里只加序号。
async fn pinyin_run(
    core: Arc<Core>,
    session: Arc<Session>,
    mut watch: watch::Receiver<Snapshot>,
    mut events: mpsc::UnboundedReceiver<pinyin_event::Event>,
    out: mpsc::Sender<Result<PinyinEvent, Status>>,
) {
    let mut seq: u64 = 0;
    watch.borrow_and_update();
    if !send_pinyin_lost(&core, &session, &mut seq, &out).await {
        return;
    }
    loop {
        tokio::select! {
            changed = watch.changed() => {
                if changed.is_err() {
                    return;
                }
                watch.borrow_and_update();
                if !send_pinyin_lost(&core, &session, &mut seq, &out).await {
                    return;
                }
            }
            event = events.recv() => {
                // 会话释放或被新流替换:流结束。
                let Some(event) = event else { return };
                seq += 1;
                if out.send(Ok(PinyinEvent { seq, event: Some(event) })).await.is_err() {
                    return;
                }
            }
            _ = out.closed() => return,
        }
    }
}

/// 检查拼音组合是否已不属于当前连接;已丢弃且还没告知的,推送 `composition_lost`。
/// 返回 false 表示客户端已经离开。
async fn send_pinyin_lost(
    core: &Core,
    session: &Session,
    seq: &mut u64,
    out: &mpsc::Sender<Result<PinyinEvent, Status>>,
) -> bool {
    let notice = {
        let mut st = session.state.lock().await;
        if st.closed {
            return true;
        }
        let current = super::pinyin::current_link(core, &st);
        sync_link(&mut st, current);
        take_notice(&mut st)
    };
    if !notice {
        return true;
    }
    *seq += 1;
    let event = PinyinEvent {
        seq: *seq,
        event: Some(pinyin_event::Event::CompositionLost(
            Failure::composition_lost().to_proto(),
        )),
    };
    out.send(Ok(event)).await.is_ok()
}
