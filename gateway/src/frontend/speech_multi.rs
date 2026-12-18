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
use pinshuo_proto::ingest::SpeechSelection;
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
    cancel_with, emit_phase, end_segment, engine_failure, has_open_stream, is_current, send_event,
    CancelError,
    Phase, Segment, LEVEL_INTERVAL, POLL_INTERVAL,
};
use super::speech_align;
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
    /// 选择卡出现的时刻。导出的决策事件(决策 0049)用它算人考虑了多久。
    pub shown_at: Instant,
}

/// Gateway 保存的最近一次选择,`SpeechReopenChoice` 用它重新打开选择卡。只有文字、引擎和次数,和选择卡上给界面的一样。
/// `items` 是各引擎的原始结果,一路一项、按引擎顺序,文字相同的也不合并:重新打开是为了在各引擎的结果里重选,
/// 而不是看合并后的同义状态。即使当时各路一致、没有弹出选择卡,也保存。
#[derive(Debug, Clone)]
pub(crate) struct LastChoice {
    pub items: Vec<Item>,
    pub differences: u32,
    /// 当时最终选用的那一路在 `items` 里的序号(人确认的或倒计时自动选用的)。没有选用过(取消、被新的语音取代)时是自动选用项所在的那一路。
    pub selected: u32,
    pub record: Vec<pb::EngineRecord>,
    /// 这段语音导出的决策事件的 seq(决策 0049),没开导出或还没选定时是 `None`。重新打开后改选的更正事件指向它。
    pub decision_seq: Option<u64>,
}

/// 最近一次选择里各引擎自己的结果(引擎 id,文字),给导出的决策事件用(决策 0049)。
fn last_choice_lanes(core: &Core) -> Vec<(String, String)> {
    core.last_choice()
        .as_ref()
        .map(|last| {
            last.items
                .iter()
                .filter_map(|item| Some((item.engine_ids.first()?.clone(), item.text.clone())))
                .collect()
        })
        .unwrap_or_default()
}

/// 各引擎的原始结果:一路一项,不按文字合并(归一后没有文字的不要)。
fn raw_items(results: &[(String, String, u32)]) -> Vec<Item> {
    results
        .iter()
        .filter(|(_, text, _)| !speech_merge::normalize(text).is_empty())
        .map(|(engine, text, score)| Item {
            engine_ids: vec![engine.clone()],
            text: text.clone(),
            score: *score,
        })
        .collect()
}

/// 合并后的某一项对应原始列表里的哪一项:它的第一个引擎那一路。
fn raw_position(raw: &[Item], merged: &Item) -> u32 {
    raw.iter()
        .position(|item| item.engine_ids.first().is_some_and(|id| merged.engine_ids.contains(id)))
        .unwrap_or(0) as u32
}

/// 通道是否需要多引擎路径:引擎列表(写的或自动推导的)有两项以上。
pub(crate) fn enabled(core: &Core) -> bool {
    core.gateway.multi_speech()
}

/// 本段里按下成功(有链路)的引擎 id,保持通道顺序。选中率条只列它们。
fn started_ids(lanes: &[Lane]) -> Vec<String> {
    lanes
        .iter()
        .filter(|lane| lane.link.is_some())
        .map(|lane| lane.id.clone())
        .collect()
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
/// `configured` 是这次按下读到的引擎列表(按顺序),调用方只读一次,这里不再读登记表。
/// `prefer` 是前端这次按下的引擎偏好,见 [`select`]。本段的通道只包括选出的引擎,之后的释放、轮询、
/// 取消、选择和排序都只看这些通道。
pub(crate) async fn press(
    core: &Arc<Core>,
    session: &Arc<Session>,
    st: &mut SessionState,
    prefer: &[String],
    configured: Vec<String>,
) -> Result<(), Failure> {
    let (ids, fell_back) = select(&configured, prefer);
    if fell_back {
        eprintln!(
            "多引擎语音:偏好的引擎都不在配置里,忽略偏好,使用全部 {} 个引擎",
            ids.len()
        );
    }
    let session_id = session.id.clone();
    // 声明了 audio-input 的引擎只用 Gateway 推来的音频(决策 0045):有这样的引擎在场就先起一次采集,再按下各引擎。
    // 采集起不来时,这些引擎的通道直接失败(不去按下它们),其余通道照常。
    let audio_lanes: Vec<bool> = ids
        .iter()
        .map(|id| core.gateway.audio_input_declared_by(id))
        .collect();
    let mut audio = if audio_lanes.iter().any(|wants| *wants) {
        super::speech::start_audio(core)
    } else {
        None
    };
    let audio_ok = audio.is_some();
    let attempts = join_all(ids.iter().zip(&audio_lanes).map(|(id, wants)| async {
        if *wants && !audio_ok {
            return LanePress::Failed {
                maybe_held: false,
                failure: None,
            };
        }
        press_lane(core, id, &session_id).await
    }))
    .await;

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

    // 选中率记录:读一小个文件,放到阻塞线程上读,失败就当没有。只列这一段里真正启动了的引擎
    // (按下时没连上、不可用或按下失败的不列),没启动的引擎不在选中率条里出现。
    let record = {
        let core = core.clone();
        let started = started_ids(&lanes);
        tokio::task::spawn_blocking(move || core.history.record(&started))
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
    // 按下成功的、声明了 audio-input 的通道各开一个推送任务;一个也没有就不留采集。
    let mut audio_attached = false;
    if let Some(sink) = audio.as_mut() {
        for (_, id, _) in &running {
            if !core.gateway.audio_input_declared_by(id) {
                continue;
            }
            if let Ok(handle) = core.gateway.speech_backend(id) {
                sink.attach(id, handle.client(), session_id.clone());
                audio_attached = true;
            }
        }
    }
    let audio = audio.filter(|_| audio_attached);
    let has_audio = audio.is_some();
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
        pressed_at: Instant::now(),
        released_at: None,
        audio,
    });
    if !emit_phase(st, SpeechPhase::Listening) {
        end_segment(core, session, st, gen, None).await;
        return Err(Failure::speech_needs_event_stream());
    }
    emit_lanes(st);
    if has_audio {
        // Gateway 自己采集了音频:电平直接从采集算,不再问各后端。
        tokio::spawn(super::speech::audio_level_task(session.clone(), gen));
    } else if let Some((_, id, link)) = running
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
    // 先停采集并让推送任务把 `end` 发出去,再发松开(决策 0045)。
    if let Some(audio) = st
        .speech
        .as_ref()
        .filter(|seg| seg.gen == gen)
        .and_then(|seg| seg.audio.as_ref())
    {
        audio.finish().await;
    }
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
        seg.released_at = Some(Instant::now());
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
        let timing = st.speech.as_ref().and_then(Segment::timing);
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
                    // 最终文字按词表替换并算分;草稿(上面两个分支)保持引擎原样。这里只做精确替换:
                    // 读音模糊匹配要等各路都到了,带着其他通道的文字做共识保护(`try_finish`,决策 0036)。
                    let corrected = core.gateway.correct_speech_exact(&fin.text);
                    lane.text = corrected.text;
                    lane.score = corrected.score;
                    lane.state = LaneState::Ready;
                    ready = true;
                    // 这一路完成:记音频时长和松开后的等待,每个引擎各记各的(决策 0034)。
                    if let Some((audio, wait)) = timing {
                        handle.note_speech_segment(audio, wait);
                    }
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

/// 对每一路已就绪的最终文字做读音模糊匹配(决策 0036)。`peers` 是**其他就绪通道**在这一步之前的文字(先整体取快照,
/// 所以结果不依赖通道的先后):窗口的写法在过半数的通道里一致就不改。返回有没有改动的通道。
/// 开关没开或词表没有可用规则时什么也不改。幂等:再调一次,已经改过的文字不会再变,分数也不会再加。
fn fuzzy_lanes(core: &Arc<Core>, st: &mut SessionState) -> bool {
    let Some(multi) = st.speech.as_mut().and_then(|seg| seg.multi.as_mut()) else {
        return false;
    };
    let snapshot: Vec<Option<String>> = multi
        .lanes
        .iter()
        .map(|lane| (lane.state == LaneState::Ready && !lane.text.trim().is_empty()).then(|| lane.text.clone()))
        .collect();
    let mut changed = false;
    for (i, lane) in multi.lanes.iter_mut().enumerate() {
        let Some(own) = &snapshot[i] else { continue };
        let peers: Vec<&str> = snapshot
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .filter_map(|(_, text)| text.as_deref())
            .collect();
        let fuzzy = core.gateway.fuzzy_speech(own, &peers);
        if fuzzy.replaced > 0 && fuzzy.text != *own {
            lane.text = fuzzy.text;
            lane.score += fuzzy.score;
            changed = true;
        }
    }
    changed
}

/// 松开之后,全部通道都有终态时汇总。还没有就什么也不做。
async fn try_finish(core: &Arc<Core>, session: &Arc<Session>, st: &mut SessionState, gen: u64) {
    if !is_current(st, gen) {
        return;
    }
    let wait_config = core.gateway.config().gateway.speech_choice_wait_ms;
    {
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
    }
    // 各路都有终态了:对每一路最终文字做读音模糊匹配,带着其他通道的文字做共识保护(决策 0036)。
    if fuzzy_lanes(core, st) {
        emit_lanes(st);
    }
    let (order, results, any_no_speech, record) = {
        let Some(multi) = st.speech.as_ref().and_then(|seg| seg.multi.as_ref()) else {
            return;
        };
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
        (order, results, heard_nothing, multi.record.clone())
    };
    // 各引擎的票权(选中率历史,没有历史时等权),只用来破平和算不确定度(决策 0032)。
    let weights = speech_align::weights_from_record(&order, &record);
    let items = speech_merge::group_scored(&results);
    // 只记数量,不记识别出的文字:排查"双击没有可重开的对比"时,看这一段有没有留下选择卡。
    if !items.is_empty() {
        // 保存各引擎的原始结果(一路一项),不论合并后是一项还是几项;只有一路有结果时没有可比的,清除更早的。
        let raw = raw_items(&results);
        eprintln!(
            "多引擎语音:汇总 {} 路有结果,合并成 {} 项,{}",
            results.len(),
            items.len(),
            if raw.len() >= 2 { "保存各路原始结果为上一次的选择" } else { "只有一路,清除上一次的选择" }
        );
        *core.last_choice() = if raw.len() >= 2 {
            let (_, spots) = speech_merge::differences(&raw);
            let auto = speech_merge::auto_index_weighted(&items, &order, &weights);
            Some(LastChoice {
                selected: raw_position(&raw, &items[auto]),
                differences: spots as u32,
                items: raw,
                record: st
                    .speech
                    .as_ref()
                    .and_then(|seg| seg.multi.as_ref())
                    .map(|multi| multi.record.clone())
                    .unwrap_or_default(),
                decision_seq: None,
            })
        } else {
            None
        };
    }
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
            // 导出(决策 0049):各路一致直接合并上屏;只有一路有结果时没有比较,记成单引擎。
            let selection = if results.len() >= 2 { SpeechSelection::AutoAgreed } else { SpeechSelection::SingleEngine };
            super::decision_log::speech(core, selection, &text, &items[0].engine_ids, None, || {
                results.iter().map(|(id, lane_text, _)| (id.clone(), lane_text.clone())).collect()
            });
            send_event(
                st,
                session_event::Event::FinalResult(pb::SpeechFinal { text }),
            );
            end_segment(core, session, st, gen, None).await;
        }
        _ => {
            let (chars, spots) = speech_merge::differences(&items);
            let auto = speech_merge::auto_index_weighted(&items, &order, &weights) as u32;
            let total = match wait_config {
                None => {
                    // 倒计时按未定槽位的熵浮动(决策 0032);对齐不出槽位(只有一路有字、文字太长)时回到按差异字数。
                    let started = Instant::now();
                    let aligned = speech_align::align(
                        &results
                            .iter()
                            .map(|(id, text, _)| speech_align::LaneText {
                                text,
                                weight: order.iter().position(|e| e == id).and_then(|i| weights.get(i)).copied().unwrap_or(1.0),
                            })
                            .collect::<Vec<_>>(),
                    );
                    eprintln!(
                        "多引擎语音:对齐 {} 个槽位,{} 个未定,不确定度 {:.2} 比特,用时 {} 微秒",
                        aligned.slots.len(),
                        aligned.open_slots().len(),
                        aligned.uncertainty_bits(),
                        started.elapsed().as_micros()
                    );
                    let wait = if aligned.slots.is_empty() { speech_merge::wait_for(chars) } else { speech_align::wait_for_bits(aligned.uncertainty_bits()) };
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
                shown_at: Instant::now(),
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
    let (text, engines, shown_for) = match st
        .speech
        .as_ref()
        .and_then(|seg| seg.multi.as_ref())
        .and_then(|multi| multi.choice.as_ref())
    {
        Some(choice) if choice.id == choice_id && choice.deadline == Some(deadline) => {
            let picked = &choice.items[choice.auto_index as usize];
            (picked.text.clone(), picked.engine_ids.clone(), choice.shown_at.elapsed())
        }
        _ => return,
    };
    super::decision_log::speech(&core, SpeechSelection::AutoCountdown, &text, &engines, Some(shown_for), || {
        last_choice_lanes(&core)
    });
    // 保存的选择里 `selected` 一开始就是自动选用的那一路,倒计时选用它不用再改。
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
    if st.speech.is_none() && st.reopened.is_some() {
        return choose_reopened(core, &mut st, request);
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
            let picked = choice.items[index].clone();
            // 导出(决策 0049):人确认,这是可信的标签。
            super::decision_log::speech(
                core,
                SpeechSelection::HumanConfirm,
                &text,
                &picked.engine_ids,
                Some(choice.shown_at.elapsed()),
                || last_choice_lanes(core),
            );
            // 人确认了一项:记下这张卡上每个引擎有没有被选中(只记次数,不记文字)。写文件放到阻塞线程,不等它。
            let answered: Vec<(String, bool)> = choice
                .items
                .iter()
                .enumerate()
                .flat_map(|(i, item)| item.engine_ids.iter().map(move |id| (id.clone(), i == index)))
                .collect();
            let history = core.history.clone();
            std::mem::drop(tokio::task::spawn_blocking(move || history.append_pick(&answered)));
            // 评测语料(决策 0032,默认关闭):各引擎自己的结果加人选的那一项。同样放到阻塞线程。
            if core.corpus.enabled() {
                let lanes: Vec<(String, String)> = core
                    .last_choice()
                    .as_ref()
                    .map(|last| last.items.iter().filter_map(|item| Some((item.engine_ids.first()?.clone(), item.text.clone()))).collect())
                    .unwrap_or_default();
                let corpus = core.corpus.clone();
                let (chosen, shown) = (picked.engine_ids.clone(), text.clone());
                std::mem::drop(tokio::task::spawn_blocking(move || corpus.append(&lanes, &chosen, &shown)));
            }
            if let Some(last) = core.last_choice().as_mut() {
                last.selected = raw_position(&last.items, &picked);
            }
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
    // 其他通道现有的文字(草稿也算)当对照,做读音模糊匹配的共识保护(决策 0036)。已就绪的通道已经做过精确替换,
    // 没就绪的先按词表替换草稿;两种情况下模糊匹配都是幂等的。
    let peers: Vec<&str> = multi
        .lanes
        .iter()
        .filter(|other| other.id != engine_id && !other.text.trim().is_empty())
        .map(|other| other.text.as_str())
        .collect();
    let base = if lane.state == LaneState::Ready {
        lane.text.clone()
    } else {
        core.gateway.correct_speech_exact(&lane.text).text
    };
    let text = core.gateway.fuzzy_speech(&base, &peers).text;
    // 导出(决策 0049):识别进行中点了某一路,立即选用。
    super::decision_log::speech(core, SpeechSelection::PickLane, &text, &[engine_id.to_string()], None, || {
        multi
            .lanes
            .iter()
            .filter(|l| !l.text.trim().is_empty())
            .map(|l| (l.id.clone(), l.text.clone()))
            .collect()
    });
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

/// 一张选择卡给前端的事件内容:高亮、剩余倒计时、选中率记录。
fn choice_event(choice: &Choice, record: Vec<pb::EngineRecord>) -> pb::SpeechChoice {
    let remaining = choice
        .deadline
        .map(|deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u32
        })
        .unwrap_or(0);
    pb::SpeechChoice {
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
        record,
    }
}

/// 推送当前选择(高亮、剩余倒计时)。
fn emit_choice(st: &SessionState) -> bool {
    let Some(seg) = st.speech.as_ref() else {
        return false;
    };
    let Some(multi) = seg.multi.as_ref() else {
        return false;
    };
    let Some(choice) = multi.choice.as_ref() else {
        return false;
    };
    send_event(
        st,
        session_event::Event::SpeechChoice(choice_event(choice, multi.record.clone())),
    )
}

// ---------------------------------------------------------------------------
// 重新打开上一次的选择(SpeechReopenChoice)
// ---------------------------------------------------------------------------

/// SpeechReopenChoice:把 Gateway 保存的上一次选择作为新的选择卡推给前端。
///
/// 先检查再动手:没有保存的选择、拼音组合未空、没有事件流都直接报错,不碰进行中的语音段。
/// 之后结束进行中的语音段(双击的第一下点按开的那一段,`end_segment` 推 ENDED 并取消各引擎),再推 SpeechChoice,
/// 所以前端看到的顺序总是先 ENDED 后 SpeechChoice。重新打开的选择卡没有倒计时,高亮在上次选用的那一项。
pub(crate) async fn reopen(core: &Arc<Core>, session: &Arc<Session>) -> Result<(), Failure> {
    let mut st = super::pinyin::live(core, session).await?;
    if !has_open_stream(&st) {
        return Err(Failure::speech_needs_event_stream());
    }
    if st.composition.is_some() {
        return Err(Failure::pinyin_composing());
    }
    let last = core.last_choice().clone();
    eprintln!("多引擎语音:重新打开上一次的选择,{}", if last.is_some() { "有" } else { "没有保存的选择" });
    let Some(last) = last else {
        return Err(Failure::no_previous_choice());
    };
    if let Some(gen) = st.speech.as_ref().map(|seg| seg.gen) {
        end_segment(core, session, &mut st, gen, None).await;
    }
    st.choice_seq += 1;
    let selected = last.selected.min(last.items.len().saturating_sub(1) as u32);
    let choice = Choice {
        id: st.choice_seq,
        items: last.items,
        highlight: selected,
        auto_index: selected,
        differences: last.differences,
        total: Duration::ZERO,
        deadline: None,
        shown_at: Instant::now(),
    };
    let event = choice_event(&choice, last.record);
    st.reopened = Some(choice);
    if !send_event(&st, session_event::Event::SpeechChoice(event)) {
        st.reopened = None;
        return Err(Failure::speech_needs_event_stream());
    }
    Ok(())
}

/// 重新打开的选择卡上的 SpeechChoose:MOVE 移动高亮,CONFIRM 把选中的文字作为 SpeechFinal 推出,再推 ENDED。
/// 不写选中率记录(同一段语音的第一次选择可能已经记过)。只改 `last_choice.selected`,下次重新打开时高亮在这一项。
fn choose_reopened(core: &Core, st: &mut SessionState, request: &pb::SpeechChooseRequest) -> Result<(), Failure> {
    let Some(choice) = st.reopened.as_mut() else {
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
            let record = core
                .last_choice()
                .as_ref()
                .map(|last| last.record.clone())
                .unwrap_or_default();
            let event = choice_event(st.reopened.as_ref().expect("checked above"), record);
            send_event(st, session_event::Event::SpeechChoice(event));
            Ok(())
        }
        ChooseAction::Confirm => {
            let text = choice.items[index].text.clone();
            let engines = choice.items[index].engine_ids.clone();
            st.reopened = None;
            let target = {
                let mut guard = core.last_choice();
                guard.as_mut().map(|last| {
                    last.selected = request.index;
                    last.decision_seq
                })
            };
            // 导出(决策 0049):重新打开后改选(或再次确认),记一条更正,指回这段语音原来的决策。
            super::decision_log::rechosen(core, target.flatten(), &text, &engines);
            send_event(st, session_event::Event::FinalResult(pb::SpeechFinal { text }));
            emit_phase(st, SpeechPhase::Ended);
            Ok(())
        }
        ChooseAction::Unspecified => Err(Failure::invalid_request("没有指定选择动作")),
        // 通道只在识别进行中才有;重新打开的选择卡上没有。
        ChooseAction::PickLane => Err(Failure::unknown_session()),
    }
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
