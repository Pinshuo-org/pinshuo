//! 事件流 SessionEvents:每个会话一条服务端流。
//!
//! - 开流时先推一次全部能力的状态(拼音、语音各一条);之后只推与上一次推送不同的状态。
//! - 每个事件带单调递增的 `seq`,同一条流内从 1 开始。
//! - 会话释放(CloseSession、前端连接断开、服务关闭)时流结束。
//! - 同一会话再次调用 SessionEvents 时,新流替换旧流,旧流随之结束。
//! - 未知或已关闭的会话:协议的 SessionEvents 没有错误分支(只有 `speech_error` 这一种携带 ClientError
//!   的事件),所以流里只推一个 `speech_error`(UNKNOWN_SESSION),然后结束。这是 master 接受的约定,
//!   协议暂无通用错误分支;这里不用 gRPC 状态表示它。
//!
//! G3 扩展位置:会话的事件通道(`SessionState.events`)传来的 `session_event::Event` 原样加上 seq 推出。
//! 语音阶段、草稿、最终结果、无语音和语音错误由 G3 经这条通道送入,不需要改这里的状态推送。

use std::collections::BTreeMap;
use std::sync::Arc;

use pinshuo_proto::client::{session_event, CapabilityStatus, SessionEvent};
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;
use tonic::Status;

use crate::Snapshot;

use super::error::Failure;
use super::session::{Core, Session};

/// 事件流的输出缓冲。
const OUT_QUEUE: usize = 32;
/// 会话的事件通道缓冲(G3 的语音事件用)。
pub(crate) const EVENT_QUEUE: usize = 64;

pub(crate) type EventStream = ReceiverStream<Result<SessionEvent, Status>>;

/// 为会话开一条事件流。调用方已确认会话存在且未释放。
pub(crate) async fn attach(core: &Core, session: &Arc<Session>) -> Result<EventStream, Failure> {
    let (event_tx, event_rx) = mpsc::channel(EVENT_QUEUE);
    {
        let mut st = session.state.lock().await;
        if st.closed {
            return Err(Failure::unknown_session());
        }
        // 替换旧流:旧的发送端被丢弃,旧流的接收端得到 None 并结束。
        st.events = Some(event_tx);
    }
    let (out_tx, out_rx) = mpsc::channel(OUT_QUEUE);
    tokio::spawn(pump(core.gateway.subscribe(), event_rx, out_tx));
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

/// 把状态变化和会话事件合成一条有序的流。
async fn pump(
    mut watch: watch::Receiver<Snapshot>,
    mut events: mpsc::Receiver<session_event::Event>,
    out: mpsc::Sender<Result<SessionEvent, Status>>,
) {
    let mut seq: u64 = 0;
    // 上一次推送的每种能力的状态。初始为空,所以开流时全部能力都会推送一次。
    let mut sent: BTreeMap<i32, CapabilityStatus> = BTreeMap::new();

    let snapshot = watch.borrow_and_update().clone();
    if !send_changed_statuses(&snapshot, &mut sent, &mut seq, &out).await {
        return;
    }
    loop {
        tokio::select! {
            changed = watch.changed() => {
                // 发送端已丢弃:Gateway 已经不存在,流结束。
                if changed.is_err() {
                    return;
                }
                let snapshot = watch.borrow_and_update().clone();
                if !send_changed_statuses(&snapshot, &mut sent, &mut seq, &out).await {
                    return;
                }
            }
            event = events.recv() => {
                // 会话释放时发送端被丢弃,流结束。
                let Some(event) = event else { return };
                seq += 1;
                if out.send(Ok(SessionEvent { seq, event: Some(event) })).await.is_err() {
                    return;
                }
            }
        }
    }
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
