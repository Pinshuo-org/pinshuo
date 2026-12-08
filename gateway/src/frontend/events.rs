//! 事件流 SessionEvents:每个会话一条服务端流。
//!
//! - 开流时先推一次全部能力的状态(拼音、语音各一条);之后只推与上一次推送不同的状态。
//! - 每个事件带单调递增的 `seq`,同一条流内从 1 开始。
//! - 会话释放(CloseSession、前端连接断开、服务关闭)时流结束。
//! - 拼音组合因后端断开、换代或不可用而丢弃时,在能力状态变化之后推送 `pinyin_composition_lost`
//!   (同一次丢失只推一次,见 `pinyin` 模块)。每次快照变化都会检查,所以不依赖前端的下一次调用。
//! - 同一会话再次调用 SessionEvents 时,新流替换旧流,旧流随之结束。
//! - 未知或已关闭的会话:协议的 SessionEvents 没有错误分支(只有 `speech_error` 这一种携带 ClientError
//!   的事件),所以流里只推一个 `speech_error`(UNKNOWN_SESSION),然后结束。这是 master 接受的约定,
//!   协议暂无通用错误分支;这里不用 gRPC 状态表示它。
//!
//! 语音(G3):语音阶段、草稿、最终结果、无语音和语音错误经会话的事件通道(`SessionState.events`)送入,
//! 由这里原样加上 seq 推出。语音段的连接丢失同样由这里检查:每次能力快照变化时调用
//! [`speech::sync_link`],段丢失时它经收尾结束段,把 speech_error 和 ENDED 送入通道,随后按序推出。
//! 客户端断开事件流(不是释放会话)时,[`speech::stream_closed`] 结束进行中的段并取消后端会话
//! (没有接收方的段无法完成)。拼音组合丢失的通知(`pinyin_composition_lost`)仍由这里直接推出,与 G2 相同。

use std::collections::BTreeMap;
use std::sync::Arc;

use pinshuo_proto::client::{session_event, CapabilityStatus, SessionEvent, StatusOverview};
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;
use tonic::Status;

use crate::{Capability, Snapshot};

use super::error::Failure;
use super::pinyin::{sync_link, take_notice};
use super::session::{Core, Session};
use super::speech;

/// 事件流的输出缓冲。
const OUT_QUEUE: usize = 32;

pub(crate) type EventStream = ReceiverStream<Result<SessionEvent, Status>>;
pub(crate) type StatusStream = ReceiverStream<Result<StatusOverview, Status>>;

/// 状态监视流(WatchStatus):不需要会话。开流先推一次完整状态,之后每次与上一次推送不同时再推一次完整状态。
/// 客户端离开(接收端已丢弃)或 Gateway 已不存在时结束。快照的变化可能被 watch 合并,所以只保证最终状态一致。
pub(crate) fn watch_status(core: &Arc<Core>) -> StatusStream {
    let (out_tx, out_rx) = mpsc::channel(OUT_QUEUE);
    let mut watch = core.gateway.subscribe();
    let mut closing = core.closing();
    tokio::spawn(async move {
        let mut sent: Option<StatusOverview> = None;
        loop {
            let overview = watch.borrow_and_update().to_overview();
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
                _ = closing.wait_for(|closing| *closing) => return,
                _ = out_tx.closed() => return,
            }
        }
    });
    ReceiverStream::new(out_rx)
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

/// 把状态变化、组合丢失和会话事件合成一条有序的流。
///
/// 每次状态快照变化(以及开流时)都会检查拼音组合是否已经不属于当前连接:若是,丢弃它并推送
/// `pinyin_composition_lost`。快照的变化可能被 watch 合并,所以这里比较的是组合记下的连接,
/// 而不是依赖看到了哪一次中间状态。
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
    if !send_lost_notice(core, session, &mut seq, out).await {
        return true;
    }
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
                if !send_lost_notice(core, session, &mut seq, out).await {
                    return true;
                }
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

/// 检查拼音组合和语音段是否已丢失(与当前连接不一致)。语音段丢失经收尾结束,其 speech_error 和 ENDED
/// 经事件通道送出(由 pump 的事件分支加序号);拼音组合的待告知丢失则直接推送 `pinyin_composition_lost`。
/// 返回 false 表示客户端已经离开。会话已释放时什么也不做。
async fn send_lost_notice(
    core: &Core,
    session: &Session,
    seq: &mut u64,
    out: &mpsc::Sender<Result<SessionEvent, Status>>,
) -> bool {
    let notice = {
        let mut st = session.state.lock().await;
        if st.closed {
            return true;
        }
        sync_link(&mut st, core.gateway.link_for(Capability::Pinyin));
        speech::sync_link(
            core,
            session,
            &mut st,
            core.gateway.link_for(Capability::Speech),
        )
        .await;
        take_notice(&mut st)
    };
    if !notice {
        return true;
    }
    *seq += 1;
    let event = SessionEvent {
        seq: *seq,
        event: Some(session_event::Event::PinyinCompositionLost(
            Failure::composition_lost().to_proto(),
        )),
    };
    out.send(Ok(event)).await.is_ok()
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
