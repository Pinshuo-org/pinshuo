//! 多引擎语音(决策 0007):`gateway.speech_engines` 配了两个以上引擎时,一段语音同时交给每个引擎识别。
//!
//! 与 `speech.rs`(单引擎)的关系:单引擎路径一行不动。`speech::press`、`release` 在配置了多引擎时转到这里;
//! `end_segment` 的收尾、`settle` 补做取消、孤儿重试也在多引擎时转到这里的"按引擎取消"。
//!
//! 生命周期(一段):
//! - 按下:每个引擎各发一次 SpeechPress(并发)。起不来的引擎成为"失败通道",其余照常;全部起不来才报错。
//!   每个起来的通道一个轮询任务(`lane_task`),录音期间就轮询草稿,推 `SpeechLanes` 全量快照。
//! - 松开:每个录音中的通道发 SpeechRelease,转入识别中;启动总超时任务(`speech_final_timeout_ms`)。
//! - 每个通道独立走到终态:READY(有最终文字,立即确认该引擎)、NO_SPEECH、FAILED。
//! - 全部通道终态后(或总超时,未完成的通道记为失败)汇总:
//!   没有文字 -> 无语音或错误;归一后只有一种文字 -> 合并,直接推 SpeechFinal;
//!   有两种以上 -> 推 SpeechChoice,段进入 Choosing,等 SpeechChoose 或倒计时到点自动选用。
//! - 段的结束仍然只经 `speech::end_segment`:先在每个仍可能持有会话的引擎上取消,再推 ENDED。
//!
//! 与前端的约定见 `protocol/client/client.proto` 的"多引擎语音"一节。
//! 隐私:识别文字只在内存里传递和推送,不写日志。

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use pinshuo_proto::client::{self as pb, session_event, ChooseAction, LaneState, SpeechPhase};
use pinshuo_proto::engine::{
    self as eng, speech_ack_response, speech_level_response, speech_poll_response,
    speech_poll_result, speech_press_response, speech_release_response, ErrorCode,
};
use tokio::time::Instant;

use crate::gateway::Link;
use crate::BackendHandle;

use super::error::Failure;
use super::session::{Core, Orphan, Session, SessionState};
use super::speech::{
    cancel_with, emit_phase, end_segment, engine_failure, is_current, send_event, CancelError,
    Phase, Segment, LEVEL_INTERVAL, POLL_INTERVAL,
};
use super::speech_merge::{self, Item};

/// 录音期间轮询草稿的间隔。草稿只是显示,不需要像松开后那样紧。
const LISTEN_POLL: Duration = Duration::from_millis(300);
/// 录音电平变化小于这个值就不推送。
const LEVEL_STEP: f32 = 0.05;

/// 多引擎语音段的状态。挂在 [`Segment::multi`] 上。
#[derive(Debug)]
pub(crate) struct Multi {
    /// 通道,顺序与配置里的 `speech_engines` 相同。
    pub lanes: Vec<Lane>,
    /// 结果不一致时的选择。None 表示还没到选择,或已合并。
    pub choice: Option<Choice>,
    /// 上一次推送的通道快照,用于去重。
    last_lanes: Option<Vec<(String, i32, String)>>,
    /// 已经为落后的通道设了限时(第一个最终结果出现时设一次)。
    straggler_armed: bool,
    /// 近 90 天每个配置的引擎被人选中的情况,按下时读一次,随本段的 SpeechLanes、SpeechChoice 推给界面。
    record: Vec<pb::EngineRecord>,
}

#[derive(Debug, Clone)]
pub(crate) struct Lane {
    pub id: String,
    /// 起来的通道的连接;失败通道为 None。
    pub link: Option<Link>,
    pub state: LaneState,
    pub text: String,
    /// 词表分(最终文字里的术语数乘加分),只在最终结果之后有值。排序用,见 `speech_merge::group_scored`。
    pub score: u32,
}

impl Lane {
    fn failed(id: &str) -> Self {
        Self {
            id: id.to_string(),
            link: None,
            state: LaneState::Failed,
            text: String::new(),
            score: 0,
        }
    }

    fn terminal(&self) -> bool {
        matches!(
            self.state,
            LaneState::Ready | LaneState::NoSpeech | LaneState::Failed
        )
    }
}

#[derive(Debug)]
pub(crate) struct Choice {
    pub id: u64,
    pub items: Vec<Item>,
    pub highlight: u32,
    pub auto_index: u32,
    pub differences: u32,
    pub total: Duration,
    /// 倒计时到点时刻。None:没有倒计时,或用户已经动过(停止)。
    pub deadline: Option<Instant>,
}

/// 通道是否需要多引擎路径:配置了两个以上引擎。
pub(crate) fn enabled(core: &Core) -> bool {
    core.gateway.config().gateway.multi_speech()
}

fn engines(core: &Core) -> Vec<String> {
    core.gateway.config().gateway.speech_engines.clone()
}

/// 按前端这次按下的偏好选出要用的引擎:配置里与偏好取交集,保持配置顺序(即优先级)。
/// 偏好为空时用全部配置的引擎,不算回退。偏好非空但交集为空时忽略偏好,用全部配置的引擎,返回 `fell_back = true`。
/// 偏好里的未知 id 不报错,只是不参与交集。
pub(crate) fn select(configured: &[String], prefer: &[String]) -> (Vec<String>, bool) {
    if prefer.is_empty() {
        return (configured.to_vec(), false);
    }
    let chosen: Vec<String> = configured
        .iter()
        .filter(|id| prefer.contains(id))
        .cloned()
        .collect();
    if chosen.is_empty() {
        (configured.to_vec(), true)
    } else {
        (chosen, false)
    }
}

// ---------------------------------------------------------------------------
// 按下、松开
// ---------------------------------------------------------------------------

/// 开始一段多引擎语音。调用方(`speech::press`)已经检查过会话、事件流、拼音组合。
/// `prefer` 是前端这次按下的引擎偏好,见 [`select`]。本段的通道只包括选出的引擎,之后的释放、轮询、
/// 取消、选择和排序都只看这些通道。
pub(crate) async fn press(
    core: &Arc<Core>,
    session: &Arc<Session>,
    st: &mut SessionState,
    prefer: &[String],
) -> Result<(), Failure> {
    let (ids, fell_back) = select(&engines(core), prefer);
    if fell_back {
        eprintln!(
            "多引擎语音:偏好的引擎都不在配置里,忽略偏好,使用全部 {} 个引擎",
            ids.len()
        );
    }
    let session_id = session.id.clone();
    let attempts = join_all(ids.iter().map(|id| press_lane(core, id, &session_id))).await;

    let mut lanes = Vec::new();
    let mut last_failure = Failure::speech_unavailable();
    for (id, attempt) in ids.iter().zip(attempts) {
        match attempt {
            LanePress::Listening { link, maybe_held } => {
                if maybe_held {
                    st.lane_cancel.insert(id.clone());
                }
                lanes.push(Lane {
                    id: id.clone(),
                    link: Some(link),
                    state: LaneState::Listening,
                    text: String::new(),
                    score: 0,
                });
            }
            LanePress::Failed {
                maybe_held,
                failure,
            } => {
                if maybe_held {
                    st.lane_cancel.insert(id.clone());
                }
                if let Some(failure) = failure {
                    last_failure = failure;
                }
                lanes.push(Lane::failed(id));
            }
        }
    }
    st.speech_needs_cancel = !st.lane_cancel.is_empty();
    let Some(first_link) = lanes.iter().find_map(|lane| lane.link) else {
        return Err(last_failure);
    };

    // 选中率记录:读一小个文件,放到阻塞线程上读,失败就当没有。
    let record = {
        let core = core.clone();
        let configured = engines(&core);
        tokio::task::spawn_blocking(move || core.history.record(&configured))
            .await
            .unwrap_or_default()
    };

    st.speech_gen += 1;
    let gen = st.speech_gen;
    let running: Vec<(usize, String, Link)> = lanes
        .iter()
        .enumerate()
        .filter_map(|(i, lane)| lane.link.map(|link| (i, lane.id.clone(), link)))
        .collect();
    st.speech = Some(Segment {
        gen,
        phase: Phase::Listening,
        link: first_link,
        last_draft: None,
        multi: Some(Multi {
            lanes,
            choice: None,
            last_lanes: None,
            straggler_armed: false,
            record,
        }),
    });
    if !emit_phase(st, SpeechPhase::Listening) {
        end_segment(core, session, st, gen, None).await;
        return Err(Failure::speech_needs_event_stream());
    }
    emit_lanes(st);
    if let Some((_, id, link)) = running
        .iter()
        .find(|(_, id, _)| core.gateway.speech_level_declared_by(id))
        .cloned()
    {
        tokio::spawn(level_task(core.clone(), session.clone(), gen, id, link));
    }
    for (index, id, link) in running {
        tokio::spawn(lane_task(
            core.clone(),
            session.clone(),
            gen,
            index,
            id,
            link,
        ));
    }
    Ok(())
}

enum LanePress {
    Listening {
        link: Link,
        maybe_held: bool,
    },
    Failed {
        maybe_held: bool,
        failure: Option<Failure>,
    },
}

async fn press_lane(core: &Core, id: &str, session_id: &str) -> LanePress {
    let Ok(handle) = core.gateway.speech_backend(id) else {
        return LanePress::Failed {
            maybe_held: false,
            failure: None,
        };
    };
    let link = handle.link();
    let mut client = handle.client();
    let request = eng::SpeechPressRequest {
        session_id: session_id.to_string(),
    };
    match handle.call(client.speech_press(request)).await {
        Ok(reply) => match reply.into_inner().outcome {
            Some(speech_press_response::Outcome::Result(())) => {
                if core.gateway.link_of(id) == Some(link) {
                    LanePress::Listening {
                        link,
                        maybe_held: true,
                    }
                } else {
                    LanePress::Failed {
                        maybe_held: true,
                        failure: None,
                    }
                }
            }
            Some(speech_press_response::Outcome::Error(error)) => LanePress::Failed {
                maybe_held: error.code == ErrorCode::SessionSpeechInProgress as i32,
                failure: Some(engine_failure(error.code)),
            },
            None => LanePress::Failed {
                maybe_held: true,
                failure: None,
            },
        },
        // 调用可能已在后端生效。
        Err(_) => LanePress::Failed {
            maybe_held: true,
            failure: None,
        },
    }
}

/// 松开:每个录音中的通道发 SpeechRelease。调用方已确认段在 Listening。
pub(crate) async fn release(
    core: &Arc<Core>,
    session: &Arc<Session>,
    st: &mut SessionState,
    gen: u64,
) -> Result<(), Failure> {
    let targets: Vec<(usize, String, Link)> =
        match st.speech.as_ref().and_then(|seg| seg.multi.as_ref()) {
            Some(multi) => multi
                .lanes
                .iter()
                .enumerate()
                .filter(|(_, lane)| lane.state == LaneState::Listening)
                .filter_map(|(i, lane)| lane.link.map(|link| (i, lane.id.clone(), link)))
                .collect(),
            None => return Err(Failure::not_in_speech()),
        };
    let session_id = session.id.clone();
    let results = join_all(
        targets
            .iter()
            .map(|(_, id, link)| release_lane(core, id, *link, &session_id)),
    )
    .await;
    if !is_current(st, gen) {
        return Err(Failure::speech_lost());
    }
    let mut last_failure = Failure::speech_unavailable();
    if let Some(multi) = st.speech.as_mut().and_then(|seg| seg.multi.as_mut()) {
        for ((index, _, _), result) in targets.iter().zip(results) {
            match result {
                Ok(()) => multi.lanes[*index].state = LaneState::Recognizing,
                Err(failure) => {
                    last_failure = failure;
                    multi.lanes[*index].state = LaneState::Failed;
                }
            }
        }
        if multi.lanes.iter().all(Lane::terminal) {
            end_segment(core, session, st, gen, None).await;
            return Err(last_failure);
        }
    }
    if let Some(seg) = st.speech.as_mut().filter(|seg| seg.gen == gen) {
        seg.phase = Phase::Recognizing;
    }
    if !emit_phase(st, SpeechPhase::Recognizing) {
        end_segment(core, session, st, gen, None).await;
        return Err(Failure::speech_needs_event_stream());
    }
    emit_lanes(st);
    tokio::spawn(timeout_task(
        core.clone(),
        session.clone(),
        gen,
        Instant::now() + core.gateway.config().gateway.speech_final_timeout(),
    ));
    Ok(())
}

async fn release_lane(core: &Core, id: &str, link: Link, session_id: &str) -> Result<(), Failure> {
    let handle = core
        .gateway
        .speech_backend(id)
        .map_err(|_| Failure::speech_unavailable())?;
    if handle.link() != link {
        return Err(Failure::speech_lost());
    }
    let mut client = handle.client();
    let request = eng::SpeechReleaseRequest {
        session_id: session_id.to_string(),
    };
    let reply = handle
        .call(client.speech_release(request))
        .await
        .map_err(|_| Failure::speech_unavailable())?
        .into_inner();
    match reply.outcome {
        Some(speech_release_response::Outcome::Result(())) => Ok(()),
        Some(speech_release_response::Outcome::Error(error)) => Err(engine_failure(error.code)),
        None => Err(Failure::internal("后端没有返回结果")),
    }
}

// ---------------------------------------------------------------------------
// 通道任务
// ---------------------------------------------------------------------------

/// 一个通道的轮询:录音期间读草稿,松开后读到最终结果或失败。
async fn lane_task(
    core: Arc<Core>,
    session: Arc<Session>,
    gen: u64,
    index: usize,
    id: String,
    link: Link,
) {
    loop {
        let recognizing = {
            let st = session.state.lock().await;
            if !is_current(&st, gen) {
                return;
            }
            match st
                .speech
                .as_ref()
                .and_then(|seg| seg.multi.as_ref().map(|m| (seg.phase, &m.lanes[index])))
            {
                Some((_, lane)) if lane.terminal() => return,
                Some((phase, _)) => phase != Phase::Listening,
                None => return,
            }
        };
        let interval = if recognizing {
            POLL_INTERVAL
        } else {
            LISTEN_POLL
        };

        let handle = match core.gateway.speech_backend(&id) {
            Ok(handle) if handle.link() == link => handle,
            _ => {
                fail_lane(&core, &session, gen, index).await;
                return;
            }
        };
        let mut client = handle.client();
        let request = eng::SpeechPollRequest {
            session_id: session.id.clone(),
        };
        let reply = handle.call(client.speech_poll(request)).await;

        let mut st = session.state.lock().await;
        if !is_current(&st, gen) {
            return;
        }
        let outcome = match reply.map(|reply| reply.into_inner().outcome) {
            Ok(Some(speech_poll_response::Outcome::Result(result))) => result.state,
            _ => {
                drop(st);
                fail_lane(&core, &session, gen, index).await;
                return;
            }
        };
        let phase = st.speech.as_ref().map(|seg| seg.phase);
        let listening = phase == Some(Phase::Listening);
        let mut ready = false;
        if let Some(multi) = st.speech.as_mut().and_then(|seg| seg.multi.as_mut()) {
            let lane = &mut multi.lanes[index];
            match outcome {
                Some(speech_poll_result::State::Draft(draft)) => lane.text = draft.text,
                // 松开之前不会有最终结果和无语音;真的来了就当草稿或忽略,不让一个异常的引擎提前结束通道。
                Some(speech_poll_result::State::FinalResult(fin)) if listening => {
                    lane.text = fin.text
                }
                Some(speech_poll_result::State::FinalResult(fin)) => {
                    // 最终文字按词表替换并算分;草稿(上面两个分支)保持引擎原样。
                    let corrected = core.gateway.correct_speech(&fin.text);
                    lane.text = corrected.text;
                    lane.score = corrected.score;
                    lane.state = LaneState::Ready;
                    ready = true;
                }
                Some(speech_poll_result::State::NoSpeech(_)) if !listening => {
                    lane.state = LaneState::NoSpeech
                }
                Some(speech_poll_result::State::NoSpeech(_))
                | Some(speech_poll_result::State::Pending(_)) => {}
                None => lane.state = LaneState::Failed,
            }
        }
        emit_lanes(&mut st);
        if ready {
            // 最终结果已经拿到:确认这个引擎(让服务计数并释放),不持锁等待。
            drop(st);
            let acked = ack_lane(&core, &id, &session.id).await;
            st = session.state.lock().await;
            if !is_current(&st, gen) {
                return;
            }
            if acked {
                st.lane_cancel.remove(&id);
                st.speech_needs_cancel = !st.lane_cancel.is_empty();
            }
        }
        let state = st
            .speech
            .as_ref()
            .and_then(|seg| seg.multi.as_ref())
            .map(|multi| multi.lanes[index].state);
        if matches!(
            state,
            Some(LaneState::Ready | LaneState::NoSpeech | LaneState::Failed)
        ) {
            if state == Some(LaneState::NoSpeech) {
                // 引擎在无语音时已结束它的会话。
                st.lane_cancel.remove(&id);
                st.speech_needs_cancel = !st.lane_cancel.is_empty();
            }
            if state == Some(LaneState::Ready) {
                arm_straggler(&core, &session, &mut st, gen);
            }
            try_finish(&core, &session, &mut st, gen).await;
            return;
        }
        drop(st);
        tokio::time::sleep(interval).await;
    }
}

/// 第一个最终结果出现后,给还没出结果的通道一个限时(`speech_straggler_wait_ms`),到点记为失败再汇总,
/// 免得一个卡住的引擎把选择卡拖到总超时。只设一次;全部有终态或没配置时什么也不做。
fn arm_straggler(core: &Arc<Core>, session: &Arc<Session>, st: &mut SessionState, gen: u64) {
    let Some(wait) = core.gateway.config().gateway.speech_straggler_wait() else {
        return;
    };
    let Some(seg) = st
        .speech
        .as_mut()
        .filter(|seg| seg.phase == Phase::Recognizing)
    else {
        return;
    };
    let Some(multi) = seg.multi.as_mut() else {
        return;
    };
    if multi.straggler_armed || multi.lanes.iter().all(Lane::terminal) {
        return;
    }
    multi.straggler_armed = true;
    tokio::spawn(timeout_task(
        core.clone(),
        session.clone(),
        gen,
        Instant::now() + wait,
    ));
}

async fn fail_lane(core: &Arc<Core>, session: &Arc<Session>, gen: u64, index: usize) {
    let mut st = session.state.lock().await;
    if !is_current(&st, gen) {
        return;
    }
    if let Some(multi) = st.speech.as_mut().and_then(|seg| seg.multi.as_mut()) {
        multi.lanes[index].state = LaneState::Failed;
    }
    emit_lanes(&mut st);
    try_finish(core, session, &mut st, gen).await;
}

/// 确认一个引擎的最终结果。引擎已经没有这个会话也算成功。
async fn ack_lane(core: &Core, id: &str, session_id: &str) -> bool {
    let Ok(handle) = core.gateway.speech_backend(id) else {
        return false;
    };
    let mut client = handle.client();
    let request = eng::SpeechAckRequest {
        session_id: session_id.to_string(),
    };
    match handle
        .call(client.speech_ack(request))
        .await
        .map(|reply| reply.into_inner().outcome)
    {
        Ok(Some(speech_ack_response::Outcome::Result(()))) => true,
        Ok(Some(speech_ack_response::Outcome::Error(error))) => {
            error.code == ErrorCode::UnknownSession as i32
        }
        _ => false,
    }
}

/// 松开后总超时:还没有终态的通道记为失败,然后汇总。
async fn timeout_task(core: Arc<Core>, session: Arc<Session>, gen: u64, deadline: Instant) {
    tokio::time::sleep_until(deadline).await;
    let mut st = session.state.lock().await;
    if !is_current(&st, gen) {
        return;
    }
    if !matches!(
        st.speech.as_ref().map(|seg| seg.phase),
        Some(Phase::Recognizing)
    ) {
        return;
    }
    if let Some(multi) = st.speech.as_mut().and_then(|seg| seg.multi.as_mut()) {
        for lane in multi.lanes.iter_mut().filter(|lane| !lane.terminal()) {
            lane.state = LaneState::Failed;
        }
    }
    emit_lanes(&mut st);
    try_finish(&core, &session, &mut st, gen).await;
}

// ---------------------------------------------------------------------------
// 汇总与选择
// ---------------------------------------------------------------------------

/// 松开之后,全部通道都有终态时汇总。还没有就什么也不做。
async fn try_finish(core: &Arc<Core>, session: &Arc<Session>, st: &mut SessionState, gen: u64) {
    if !is_current(st, gen) {
        return;
    }
    let wait_config = core.gateway.config().gateway.speech_choice_wait_ms;
    let (order, results, any_no_speech) = {
        let Some(seg) = st.speech.as_ref() else {
            return;
        };
        if seg.phase != Phase::Recognizing {
            return;
        }
        let Some(multi) = seg.multi.as_ref() else {
            return;
        };
        if !multi.lanes.iter().all(Lane::terminal) {
            return;
        }
        // 自动选用的优先级是本段的通道顺序(配置顺序里选出的那些)。
        let order: Vec<String> = multi.lanes.iter().map(|lane| lane.id.clone()).collect();
        let results: Vec<(String, String, u32)> = multi
            .lanes
            .iter()
            .filter(|lane| lane.state == LaneState::Ready && !lane.text.trim().is_empty())
            .map(|lane| (lane.id.clone(), lane.text.clone(), lane.score))
            .collect();
        // 有通道给出了结果但归一后没有文字(只有标点),也按没听到处理,不当作失败。
        let heard_nothing = multi
            .lanes
            .iter()
            .any(|lane| matches!(lane.state, LaneState::NoSpeech | LaneState::Ready));
        (order, results, heard_nothing)
    };
    let items = speech_merge::group_scored(&results);
    match items.len() {
        0 => {
            if any_no_speech {
                send_event(st, session_event::Event::NoSpeech(pb::SpeechNoSpeech {}));
                end_segment(core, session, st, gen, None).await;
            } else {
                end_segment(core, session, st, gen, Some(Failure::speech_unavailable())).await;
            }
        }
        1 => {
            let text = items[0].text.clone();
            send_event(
                st,
                session_event::Event::FinalResult(pb::SpeechFinal { text }),
            );
            end_segment(core, session, st, gen, None).await;
        }
        _ => {
            let (chars, spots) = speech_merge::differences(&items);
            let auto = speech_merge::auto_index(&items, &order) as u32;
            let total = match wait_config {
                None => {
                    let wait = speech_merge::wait_for(chars);
                    // 多数一致:大多数引擎已经同意,倒计时缩短(决策 0027);按方向键移动高亮仍会停住它。
                    Some(if speech_merge::has_majority(&items) { wait.min(speech_merge::MAJORITY_WAIT) } else { wait })
                }
                Some(0) => None,
                Some(ms) => Some(Duration::from_millis(ms)),
            };
            st.choice_seq += 1;
            let choice = Choice {
                id: st.choice_seq,
                items,
                highlight: auto,
                auto_index: auto,
                differences: spots as u32,
                total: total.unwrap_or_default(),
                deadline: total.map(|total| Instant::now() + total),
            };
            let deadline = choice.deadline;
            let choice_id = choice.id;
            if let Some(seg) = st.speech.as_mut().filter(|seg| seg.gen == gen) {
                seg.phase = Phase::Choosing;
                if let Some(multi) = seg.multi.as_mut() {
                    multi.choice = Some(choice);
                }
            }
            if !emit_choice(st) {
                end_segment(core, session, st, gen, None).await;
                return;
            }
            if let Some(deadline) = deadline {
                tokio::spawn(countdown_task(
                    core.clone(),
                    session.clone(),
                    gen,
                    choice_id,
                    deadline,
                ));
            }
        }
    }
}

/// 倒计时到点:用户没动过(deadline 没被清掉)就自动选用 auto_index 那一项。
async fn countdown_task(
    core: Arc<Core>,
    session: Arc<Session>,
    gen: u64,
    choice_id: u64,
    deadline: Instant,
) {
    tokio::time::sleep_until(deadline).await;
    let mut st = session.state.lock().await;
    if !is_current(&st, gen) {
        return;
    }
    let text = match st
        .speech
        .as_ref()
        .and_then(|seg| seg.multi.as_ref())
        .and_then(|multi| multi.choice.as_ref())
    {
        Some(choice) if choice.id == choice_id && choice.deadline == Some(deadline) => {
            choice.items[choice.auto_index as usize].text.clone()
        }
        _ => return,
    };
    send_event(
        &st,
        session_event::Event::FinalResult(pb::SpeechFinal { text }),
    );
    end_segment(&core, &session, &mut st, gen, None).await;
}

/// SpeechChoose:移动高亮(停止倒计时)或确认一项。
pub(crate) async fn choose(
    core: &Arc<Core>,
    session: &Arc<Session>,
    request: &pb::SpeechChooseRequest,
) -> Result<(), Failure> {
    let mut st = session.state.lock().await;
    if st.closed {
        return Err(Failure::unknown_session());
    }
    if request.action == ChooseAction::PickLane as i32 {
        return pick_lane(core, session, &mut st, &request.engine_id).await;
    }
    let Some(seg) = st.speech.as_mut() else {
        return Err(Failure::unknown_session());
    };
    let gen = seg.gen;
    let Some(choice) = seg.multi.as_mut().and_then(|multi| multi.choice.as_mut()) else {
        return Err(Failure::unknown_session());
    };
    if choice.id != request.choice_id {
        return Err(Failure::unknown_session());
    }
    let index = request.index as usize;
    if index >= choice.items.len() {
        return Err(Failure::invalid_request("选择的序号超出范围"));
    }
    match ChooseAction::try_from(request.action).unwrap_or(ChooseAction::Unspecified) {
        ChooseAction::Move => {
            choice.highlight = request.index;
            choice.deadline = None;
            emit_choice(&st);
            Ok(())
        }
        ChooseAction::Confirm => {
            let text = choice.items[index].text.clone();
            // 人确认了一项:记下这张卡上每个引擎有没有被选中(只记次数,不记文字)。写文件放到阻塞线程,不等它。
            let answered: Vec<(String, bool)> = choice
                .items
                .iter()
                .enumerate()
                .flat_map(|(i, item)| item.engine_ids.iter().map(move |id| (id.clone(), i == index)))
                .collect();
            let history = core.history.clone();
            std::mem::drop(tokio::task::spawn_blocking(move || history.append_pick(&answered)));
            send_event(
                &st,
                session_event::Event::FinalResult(pb::SpeechFinal { text }),
            );
            end_segment(core, session, &mut st, gen, None).await;
            Ok(())
        }
        ChooseAction::Unspecified => Err(Failure::invalid_request("没有指定选择动作")),
        ChooseAction::PickLane => unreachable!("PICK_LANE 在上面已经处理"),
    }
}

/// SpeechChoose(PICK_LANE):识别还在进行时(录音中或等结果,选择卡还没出现),用户点了某一路通道。
/// 立即选用这一路此刻的文字(最终文字按原样,草稿按词表替换),推 SpeechFinal 并结束这一段;
/// `end_segment` 会取消其余通道,录音随之停止。不计入选中率记录:草稿不是最终文字,不能和选择卡上的人工选择放在一起算。
async fn pick_lane(
    core: &Arc<Core>,
    session: &Arc<Session>,
    st: &mut SessionState,
    engine_id: &str,
) -> Result<(), Failure> {
    let Some(seg) = st.speech.as_ref() else {
        return Err(Failure::unknown_session());
    };
    if !matches!(seg.phase, Phase::Listening | Phase::Recognizing) {
        return Err(Failure::unknown_session());
    }
    let gen = seg.gen;
    let Some(multi) = seg.multi.as_ref() else {
        return Err(Failure::unknown_session());
    };
    let Some(lane) = multi.lanes.iter().find(|lane| lane.id == engine_id) else {
        return Err(Failure::invalid_request("没有这一路通道"));
    };
    if !matches!(
        lane.state,
        LaneState::Listening | LaneState::Recognizing | LaneState::Ready
    ) || lane.text.trim().is_empty()
    {
        return Err(Failure::invalid_request("这一路还没有文字"));
    }
    let text = if lane.state == LaneState::Ready {
        lane.text.clone()
    } else {
        core.gateway.correct_speech(&lane.text).text
    };
    send_event(st, session_event::Event::FinalResult(pb::SpeechFinal { text }));
    end_segment(core, session, st, gen, None).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// 事件
// ---------------------------------------------------------------------------

/// 推送通道全量快照。内容与上一次相同时不推。返回是否推送了。
fn emit_lanes(st: &mut SessionState) -> bool {
    let snapshot: Vec<(String, i32, String)> =
        match st.speech.as_ref().and_then(|seg| seg.multi.as_ref()) {
            Some(multi) => multi
                .lanes
                .iter()
                .map(|lane| (lane.id.clone(), lane.state as i32, lane.text.clone()))
                .collect(),
            None => return false,
        };
    let Some(multi) = st.speech.as_mut().and_then(|seg| seg.multi.as_mut()) else {
        return false;
    };
    if multi.last_lanes.as_ref() == Some(&snapshot) {
        return false;
    }
    let lanes = snapshot
        .iter()
        .map(|(engine_id, state, text)| pb::SpeechLane {
            engine_id: engine_id.clone(),
            state: *state,
            text: text.clone(),
        })
        .collect();
    multi.last_lanes = Some(snapshot);
    let record = multi.record.clone();
    send_event(
        st,
        session_event::Event::SpeechLanes(pb::SpeechLanes { lanes, record }),
    )
}

/// 推送当前选择(高亮、剩余倒计时)。
fn emit_choice(st: &SessionState) -> bool {
    let Some(choice) = st
        .speech
        .as_ref()
        .and_then(|seg| seg.multi.as_ref())
        .and_then(|multi| multi.choice.as_ref())
    else {
        return false;
    };
    let remaining = choice
        .deadline
        .map(|deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u32
        })
        .unwrap_or(0);
    let event = pb::SpeechChoice {
        choice_id: choice.id,
        items: choice
            .items
            .iter()
            .map(|item| pb::SpeechChoiceItem {
                engine_ids: item.engine_ids.clone(),
                text: item.text.clone(),
            })
            .collect(),
        highlight: choice.highlight,
        auto_index: choice.auto_index,
        countdown_ms: remaining,
        countdown_total_ms: if choice.deadline.is_some() {
            choice.total.as_millis() as u32
        } else {
            0
        },
        differences: choice.differences,
        record: st
            .speech
            .as_ref()
            .and_then(|seg| seg.multi.as_ref())
            .map(|multi| multi.record.clone())
            .unwrap_or_default(),
    };
    send_event(st, session_event::Event::SpeechChoice(event))
}

// ---------------------------------------------------------------------------
// 输入电平
// ---------------------------------------------------------------------------

/// 录音期间向第一个声明了电平的引擎取输入电平,明显变化时推送。尽力而为,失败只让任务结束。
async fn level_task(core: Arc<Core>, session: Arc<Session>, gen: u64, id: String, link: Link) {
    let mut last_sent: Option<f32> = None;
    loop {
        {
            let st = session.state.lock().await;
            let listening = matches!(&st.speech, Some(seg) if seg.gen == gen && seg.phase == Phase::Listening)
                && !st.closed;
            if !listening {
                return;
            }
        }
        let Ok(handle) = core.gateway.speech_backend(&id) else {
            return;
        };
        if handle.link() != link {
            return;
        }
        let mut client = handle.client();
        let request = eng::SpeechLevelRequest {
            session_id: session.id.clone(),
        };
        let reply =
            tokio::time::timeout(handle.request_timeout(), client.speech_level(request)).await;
        let level = match reply {
            Ok(Ok(reply)) => match reply.into_inner().outcome {
                Some(speech_level_response::Outcome::Result(result)) => {
                    result.level.clamp(0.0, 1.0)
                }
                _ => return,
            },
            _ => return,
        };
        let step = (level / LEVEL_STEP).round() * LEVEL_STEP;
        if last_sent.map_or(true, |last| (step - last).abs() >= LEVEL_STEP / 2.0) {
            let st = session.state.lock().await;
            if !is_current(&st, gen) {
                return;
            }
            if !send_event(
                &st,
                session_event::Event::SpeechLevel(pb::SpeechLevel {
                    level: step.min(1.0),
                }),
            ) {
                return;
            }
            last_sent = Some(step);
        }
        tokio::time::sleep(LEVEL_INTERVAL).await;
    }
}

// ---------------------------------------------------------------------------
// 收尾:按引擎取消
// ---------------------------------------------------------------------------

/// 在每个可能仍持有本会话的引擎上取消。成功或引擎报告会话不存在的,从 `lane_cancel` 里移除;
/// 其余留下,下次调用前补做。`wait` 是等引擎可达的上限(收尾用 [`BACKEND_WAIT`],补做用 0)。
pub(crate) async fn release_lanes(
    core: &Core,
    session_id: &str,
    st: &mut SessionState,
    wait: Duration,
) {
    let ids: Vec<String> = st.lane_cancel.iter().cloned().collect();
    let done = join_all(ids.iter().map(|id| cancel_lane(core, id, session_id, wait))).await;
    for (id, ok) in ids.iter().zip(done) {
        if ok {
            st.lane_cancel.remove(id);
        }
    }
    st.speech_needs_cancel = !st.lane_cancel.is_empty();
}

/// 孤儿重试:会话已释放,只剩引擎上的取消没做完。`lanes` 里做成功的会被移除。返回是否全部完成。
pub(crate) async fn cancel_orphan(core: &Core, orphan: &mut Orphan) -> bool {
    let ids = orphan.lanes.clone();
    let done = join_all(
        ids.iter()
            .map(|id| cancel_lane(core, id, &orphan.id, Duration::ZERO)),
    )
    .await;
    let remaining: Vec<String> = ids
        .into_iter()
        .zip(done)
        .filter(|(_, ok)| !ok)
        .map(|(id, _)| id)
        .collect();
    orphan.lanes = remaining;
    orphan.lanes.is_empty()
}

async fn cancel_lane(core: &Core, id: &str, session_id: &str, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        let handle: Result<BackendHandle, _> = core.gateway.speech_backend(id);
        match handle {
            Ok(handle) => match cancel_with(handle, session_id).await {
                Ok(()) => return true,
                Err(CancelError::Unreachable) if Instant::now() < deadline => {
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
                Err(_) => return false,
            },
            Err(_) if Instant::now() < deadline => tokio::time::sleep(POLL_INTERVAL).await,
            Err(_) => return false,
        }
    }
}

/// 以集合形式取出待取消的引擎(释放会话时记入孤儿)。
pub(crate) fn take_pending(st: &mut SessionState) -> Vec<String> {
    let pending: BTreeSet<String> = std::mem::take(&mut st.lane_cancel);
    pending.into_iter().collect()
}
