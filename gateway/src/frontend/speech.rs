//! 语音会话(G3):按住说话、草稿、最终结果、无语音、取消,以及与拼音的互斥(合并上屏)。
//!
//! 与 `protocol/client/client.proto` 的约定:
//! - SpeechPress 开始录音(阶段 LISTENING),SpeechRelease 松开并开始识别(RECOGNIZING),SpeechCancel 随时丢弃。
//!   三者都是一元 RPC,只返回能否接受;草稿、最终结果、无语音、阶段变化和语音错误都经 SessionEvents 推送。
//! - 同一会话同一时间只有一段语音。开始前拼音组合必须为空,否则返回 PINYIN_COMPOSING,组合保留。
//! - 语音段进行中,拼音按键、翻页和选词返回 SPEECH_IN_PROGRESS(见 `pinyin::reject_during_speech`)。
//!   段结束(推出 ENDED)之后拼音恢复。
//! - 最终结果每段只推一次。
//! - ENDED 的语义:后端可达时,推出 ENDED 之后引擎已释放(见下面的收尾)。
//!
//! 收尾(G3 调优 1):所有结束语音段的路径都经过同一个函数 [`end_segment`]:正常结束、超时、取消、
//! 无语音、连接变化(能力快照或松开时的探测)、轮询回复为空、前端事件流断开。它先经
//! [`release_on_engine`] 在引擎上取消本会话的语音(取消成功,或后端明确报告会话不存在,都算已释放),
//! 然后才推出 speech_error(如有)和 ENDED。CloseSession 的释放(`session::release`)也经同一个
//! `release_on_engine`。
//! - 取消失败或超时(后端不可用)时,记为待取消(`speech_needs_cancel`),段照样结束。
//!   这时 ENDED 可能先于引擎释放;下一次语音、取消、释放或拼音调用前补做。
//! - 等待后端可达的上限是 [`BACKEND_WAIT`],用来覆盖静默重启时的重连。在上限之内,调用没有到达后端时重试;取消的调用本身受后端的请求超时限制。
//!
//! 与 G2 拼音的对应(同一套机制):
//! - 连接:段开始时记下后端连接(`Link`)。之后每次识别唤醒、每次回复之后、以及能力快照变化
//!   (事件流的 pump 调用 [`sync_link`])都比较连接。不一致即段丢失,告知 speech_error 并结束。
//! - 静默重启:松开前经 GetHealth 探测一次(与拼音相同),让已经断开的传输连接先重建,然后比较连接。
//! - 后端可能仍持有会话(调用超时、传输失败、段丢失、最终结果未确认)时,置 `speech_needs_cancel`,
//!   下次语音、取消、释放或拼音调用前补做 SpeechCancel;失败的记入 orphans(释放时)。
//!
//! 语音段的生命周期(`Segment`):
//! - `Listening`:SpeechPress 已接受,等待松开。
//! - `Recognizing`:SpeechRelease 已接受,由识别任务轮询后端(SpeechPoll)直到最终结果、无语音、
//!   错误或超时(`speech_final_timeout_ms`)。最终结果经 SpeechAck 确认后同样进入收尾。
//! - 结束(`end_segment`):段被清空,后端收尾,然后推出 speech_error(如有)和 ENDED。之后段的任何后台工作
//!   都会发现自己过期并退出。
//!
//! 设计决定(本期的选择,在 README 里列出):
//! - 开始语音要求事件流已打开:结果只经 SessionEvents 送达。没有流时返回 INVALID_REQUEST。
//! - 取消的语义:只要本地段已结束,Cancel 就成功。后端取消失败时记为待做(`speech_needs_cancel`),不让 Cancel 失败。
//!   这样 Cancel 在任何状态下都幂等,并且不会因后端不可用而报错。
//! - 事件通道无界(见 `session.rs`),事件从持锁的代码直接送入;不存在阻塞发送。
//! - 语音段的识别超时从松开时开始计算,超时即 speech_error(CAPABILITY_UNAVAILABLE),然后 ENDED。
//!
//! 隐私:识别文字只在内存里传递和推送,不写日志。所有错误说明都是固定文字,不含识别文字。

use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

use pinshuo_proto::client::{self as pb, session_event, SpeechPhase};
use pinshuo_proto::engine::{
    self as eng, speech_ack_response, speech_cancel_response, speech_level_response,
    speech_poll_response, speech_poll_result, speech_press_response, speech_release_response,
    ErrorCode,
};

use crate::audio::{AudioConfig, SegmentAudio};
use crate::gateway::Link;
use crate::{BackendHandle, CallError, Capability};

use super::error::Failure;
use super::pinyin;
use super::session::{Core, Session, SessionState};

/// 两次轮询之间的等待。假后端的脚本很短,这个间隔不影响测试的速度。
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// 录音中两次取输入电平之间的等待。音量条不需要更快,也不该给后端添负担。
pub(crate) const LEVEL_INTERVAL: Duration = Duration::from_millis(100);

/// 电平变化小于这个值就不推送(量化步长),避免音量条的事件流在静音附近抖个不停。
const LEVEL_STEP: f32 = 0.05;

/// 收尾时等待后端可达的上限。静默重启之后连接需要重建;超过这个时间仍不可达,就记为待取消,
/// 段照样结束(ENDED 可能先于引擎释放,见模块说明)。
pub(crate) const BACKEND_WAIT: Duration = Duration::from_secs(1);

/// 进行中的语音段。
#[derive(Debug)]
pub(crate) struct Segment {
    /// 段的编号(见 `SessionState::speech_gen`)。
    pub gen: u64,
    pub phase: Phase,
    /// 段所在的后端连接。连接变化即段丢失。
    pub link: Link,
    /// 最近一次推送的草稿,只用于去重。
    pub last_draft: Option<String>,
    /// 多引擎语音(决策 0007)的通道和选择状态。None 表示单引擎段。多引擎段的 `link` 是第一个通道的连接,只作占位。
    pub multi: Option<super::speech_multi::Multi>,
    /// 按下被后端接受的时刻。和 `released_at` 一起近似音频时长(音频不经过 Gateway),只用于调用统计(决策 0034)。
    pub pressed_at: Instant,
    /// 松开被后端接受的时刻;还在录音时为 None。
    pub released_at: Option<Instant>,
    /// Gateway 统一采集的音频和各引擎的推送任务(决策 0045)。只有声明了 `audio-input` 的引擎在场时才有;段结束随段丢弃。
    pub audio: Option<SegmentAudio>,
}

impl Segment {
    /// 近似音频时长(按下到松开)和松开到此刻的等待。还没松开时是 None。
    pub(crate) fn timing(&self) -> Option<(std::time::Duration, std::time::Duration)> {
        let released = self.released_at?;
        Some((
            released.saturating_duration_since(self.pressed_at),
            Instant::now().saturating_duration_since(released),
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    /// 录音中(SpeechPress 已接受)。
    Listening,
    /// 识别中(SpeechRelease 已接受)。
    Recognizing,
    /// 多引擎语音:各通道结果不一致,等用户选择(SpeechChoose)或倒计时自动选用。
    Choosing,
}

// ---------------------------------------------------------------------------
// 对外入口:每个 RPC 一个函数
// ---------------------------------------------------------------------------

/// 开始语音(SpeechPress)。`prefer` 是前端这次按下想用的引擎(空表示没有偏好);只在多引擎时生效,见 `speech_multi::press`。
pub(crate) async fn press(core: &Arc<Core>, session: &Arc<Session>, prefer: &[String]) -> Result<(), Failure> {
    // `live` 在返回前补做待取消的语音会话。
    let mut st = pinyin::live(core, session).await?;
    if st.speech.is_some() {
        return Err(Failure::speech_in_progress());
    }
    if !has_open_stream(&st) {
        return Err(Failure::speech_needs_event_stream());
    }
    if st.composition.is_some() {
        // 组合不丢弃:前端自行选词或重置。
        return Err(Failure::pinyin_composing());
    }
    pinyin::retry_orphans(core).await;
    st.reopened = None; // 新的一段取代重新打开的选择卡

    // 一次按下只读一次引擎列表:它决定走单引擎还是多引擎路径,多引擎时也用它决定引擎。
    let engines = core.gateway.engine_list(crate::status::Capability::Speech);
    if engines.len() >= 2 {
        return super::speech_multi::press(core, session, &mut st, prefer, engines).await;
    }
    let handle = speech_handle(core)?;
    let link = handle.link();
    let mut client = handle.client();
    // 声明了 audio-input 的引擎只用 Gateway 推来的音频(决策 0045):先起采集再按下,这样偏移 0 不会晚于按下。
    // 采集起不来就这一段不可用,不让引擎去读别的麦克风。
    let mut audio = if core.gateway.audio_input_declared() {
        match start_audio(core) {
            Some(audio) => Some(audio),
            None => return Err(Failure::speech_unavailable()),
        }
    } else {
        None
    };
    let request = eng::SpeechPressRequest {
        session_id: session.id.clone(),
    };
    let reply = match handle.call(client.speech_press(request)).await {
        Ok(reply) => reply.into_inner(),
        Err(_) => {
            // 调用可能已在后端生效,记为待取消。
            st.speech_needs_cancel = true;
            return Err(Failure::speech_unavailable());
        }
    };
    if !still_linked(core, link) {
        st.speech_needs_cancel = true;
        return Err(Failure::speech_unavailable());
    }
    match reply.outcome {
        Some(speech_press_response::Outcome::Result(())) => {
            if let Some(audio) = audio.as_mut() {
                audio.attach(handle.id(), handle.client(), session.id.clone());
            }
            let has_audio = audio.is_some();
            st.speech_gen += 1;
            let gen = st.speech_gen;
            st.speech = Some(Segment {
                gen,
                phase: Phase::Listening,
                link,
                last_draft: None,
                multi: None,
                pressed_at: Instant::now(),
                released_at: None,
                audio,
            });
            if !emit_phase(&st, SpeechPhase::Listening) {
                end_segment(core, session, &mut st, gen, None).await;
                return Err(Failure::speech_needs_event_stream());
            }
            // Gateway 自己采集音频时,电平直接从采集算(不问后端);否则后端声明了输入电平就后台向它取。
            // 取不到不影响语音本身。
            if has_audio {
                tokio::spawn(audio_level_task(session.clone(), gen));
            } else if core.gateway.speech_level_declared() {
                tokio::spawn(level_task(core.clone(), session.clone(), gen, link));
            }
            Ok(())
        }
        Some(speech_press_response::Outcome::Error(error)) => {
            if error.code == ErrorCode::SessionSpeechInProgress as i32 {
                // 后端仍持有本会话的语音,而 Gateway 没有这一段:记为待取消,下次先清掉。
                st.speech_needs_cancel = true;
            }
            Err(engine_failure(error.code))
        }
        None => {
            st.speech_needs_cancel = true;
            Err(Failure::internal("后端没有返回结果"))
        }
    }
}

/// 松开语音(SpeechRelease):开始识别,并在后台轮询后端直到结束。
pub(crate) async fn release(core: &Arc<Core>, session: &Arc<Session>) -> Result<(), Failure> {
    // `live` 在返回前补做待取消的语音会话。
    let mut st = pinyin::live(core, session).await?;
    let (gen, expected, multi) = match &st.speech {
        Some(seg) if seg.phase == Phase::Listening => (seg.gen, seg.link, seg.multi.is_some()),
        _ => return Err(Failure::not_in_speech()),
    };
    if multi {
        return super::speech_multi::release(core, session, &mut st, gen).await;
    }

    // 先经当前连接探测一次,让静默重启的传输连接在比较之前重建(见 G2 的拼音探测)。
    probe(core).await;
    // 探测失败时句柄已把语音标为不可用,连接也已变化:这是段丢失,不是后端不可用。
    if core.gateway.current_link_of(expected) != Some(expected) {
        end_segment(core, session, &mut st, gen, None).await;
        return Err(Failure::speech_lost());
    }
    let handle = match speech_handle_at(core, Some(expected)) {
        Ok(handle) => handle,
        Err(failure) => {
            end_segment(core, session, &mut st, gen, None).await;
            return Err(failure);
        }
    };
    if handle.link() != expected {
        end_segment(core, session, &mut st, gen, None).await;
        return Err(Failure::speech_lost());
    }
    let link = handle.link();
    let mut client = handle.client();
    // 先停采集并让推送任务把 `end` 发出去,再发松开:引擎收到 SpeechRelease 时音频已经到齐。
    if let Some(audio) = st.speech.as_ref().filter(|seg| seg.gen == gen).and_then(|seg| seg.audio.as_ref()) {
        audio.finish().await;
    }
    let request = eng::SpeechReleaseRequest {
        session_id: session.id.clone(),
    };
    let reply = match handle.call(client.speech_release(request)).await {
        Ok(reply) => reply.into_inner(),
        Err(_) => {
            end_segment(core, session, &mut st, gen, None).await;
            return Err(Failure::speech_unavailable());
        }
    };
    if !still_linked(core, link) {
        end_segment(core, session, &mut st, gen, None).await;
        return Err(Failure::speech_lost());
    }
    match reply.outcome {
        Some(speech_release_response::Outcome::Result(())) => {
            if let Some(seg) = st.speech.as_mut().filter(|seg| seg.gen == gen) {
                seg.phase = Phase::Recognizing;
                seg.released_at = Some(Instant::now());
            }
            if !emit_phase(&st, SpeechPhase::Recognizing) {
                end_segment(core, session, &mut st, gen, None).await;
                return Err(Failure::speech_needs_event_stream());
            }
            tokio::spawn(recognize(core.clone(), session.clone(), gen, link));
            Ok(())
        }
        Some(speech_release_response::Outcome::Error(error)) => {
            // 收尾仍然取消:引擎若还持有会话,取消会释放它;若已不持有,答复是会话不存在,同样算已释放。
            end_segment(core, session, &mut st, gen, None).await;
            Err(engine_failure(error.code))
        }
        None => {
            end_segment(core, session, &mut st, gen, None).await;
            Err(Failure::internal("后端没有返回结果"))
        }
    }
}

/// 多引擎语音的选择(SpeechChoose)。没有多引擎段或没有选择时返回 UNKNOWN_SESSION。
pub(crate) async fn choose(
    core: &Arc<Core>,
    session: &Arc<Session>,
    request: &pb::SpeechChooseRequest,
) -> Result<(), Failure> {
    super::speech_multi::choose(core, session, request).await
}

/// 重新打开上一次的选择卡(SpeechReopenChoice)。见 `speech_multi::reopen`。
pub(crate) async fn reopen_choice(core: &Arc<Core>, session: &Arc<Session>) -> Result<(), Failure> {
    super::speech_multi::reopen(core, session).await
}

/// 取消语音(SpeechCancel)。幂等:没有进行中的语音且没有待取消的后端会话时直接成功。
pub(crate) async fn cancel(core: &Arc<Core>, session: &Arc<Session>) -> Result<(), Failure> {
    // `live` 在返回前补做待取消的语音会话。
    let mut st = pinyin::live(core, session).await?;
    st.reopened = None; // 重新打开的选择卡上按 Esc
    if let Some(gen) = st.speech.as_ref().map(|seg| seg.gen) {
        end_segment(core, session, &mut st, gen, None).await;
    }
    Ok(())
}

/// 语音段的当前连接,用来 [`sync_link`]:单后端段看它自己的后端,否则看当前的路由。
pub(crate) fn current_link(core: &Core, st: &SessionState) -> Option<Link> {
    match st.speech.as_ref() {
        Some(segment) if segment.multi.is_none() => core.gateway.current_link_of(segment.link),
        _ => core.gateway.link_for(Capability::Speech),
    }
}

/// 事件流的 pump 在能力快照变化时调用(开流时和每次变化时)。语音段的连接与当前语音连接不一致,
/// 即段丢失:经收尾结束段,推出 speech_error 和 ENDED(经事件通道,由 pump 加序号)。
/// 返回是否结束了一段。
pub(crate) async fn sync_link(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    current: Option<Link>,
) -> bool {
    let Some(seg) = st.speech.as_ref() else {
        return false;
    };
    // 多引擎段的每个通道自己盯着自己的连接(见 `speech_multi::lane_task`)。
    if seg.multi.is_some() || Some(seg.link) == current {
        return false;
    }
    let gen = seg.gen;
    end_segment(core, session, st, gen, Some(Failure::speech_lost())).await;
    true
}

/// 前端的事件流断开(而不是会话被释放)时由 pump 调用。没有接收方的段无法完成,所以结束它并取消后端的会话。
/// 若会话已经换上新的事件流,或已释放,什么也不做。
pub(crate) async fn stream_closed(core: &Core, session: &Session) {
    let mut st = session.state.lock().await;
    if st.closed || has_open_stream(&st) {
        return;
    }
    if let Some(gen) = st.speech.as_ref().map(|seg| seg.gen) {
        end_segment(core, session, &mut st, gen, None).await;
    }
}

// ---------------------------------------------------------------------------
// 识别任务
// ---------------------------------------------------------------------------

/// 松开后在后台轮询后端,直到段结束。不持有会话的状态锁去等待后端。
async fn recognize(core: Arc<Core>, session: Arc<Session>, gen: u64, link: Link) {
    let limit = core.gateway.config().gateway.speech_final_timeout();
    let deadline = Instant::now() + limit;
    loop {
        if !is_active(&session, gen).await {
            return;
        }
        if Instant::now() >= deadline {
            let mut st = session.state.lock().await;
            end_segment(
                &core,
                &session,
                &mut st,
                gen,
                Some(Failure::speech_timeout()),
            )
            .await;
            return;
        }
        let handle = match speech_handle_at(&core, Some(link)) {
            Ok(handle) => handle,
            Err(failure) => {
                let mut st = session.state.lock().await;
                end_segment(&core, &session, &mut st, gen, Some(failure)).await;
                return;
            }
        };
        if handle.link() != link {
            let mut st = session.state.lock().await;
            end_segment(&core, &session, &mut st, gen, Some(Failure::speech_lost())).await;
            return;
        }

        let mut client = handle.client();
        let request = eng::SpeechPollRequest {
            session_id: session.id.clone(),
        };
        let reply = handle.call(client.speech_poll(request)).await;

        let mut st = session.state.lock().await;
        if !is_current(&st, gen) {
            return;
        }
        let reply = match reply {
            Ok(reply) => reply.into_inner(),
            Err(_) => {
                end_segment(
                    &core,
                    &session,
                    &mut st,
                    gen,
                    Some(Failure::speech_unavailable()),
                )
                .await;
                return;
            }
        };
        // 回复必须来自段所在的连接;否则不能确定它属于这一段。
        if !still_linked(&core, link) {
            end_segment(&core, &session, &mut st, gen, Some(Failure::speech_lost())).await;
            return;
        }
        let result = match reply.outcome {
            Some(speech_poll_response::Outcome::Result(result)) => result,
            Some(speech_poll_response::Outcome::Error(error)) => {
                end_segment(
                    &core,
                    &session,
                    &mut st,
                    gen,
                    Some(engine_failure(error.code)),
                )
                .await;
                return;
            }
            None => {
                end_segment(
                    &core,
                    &session,
                    &mut st,
                    gen,
                    Some(Failure::internal("后端没有返回结果")),
                )
                .await;
                return;
            }
        };
        match result.state {
            Some(speech_poll_result::State::Pending(_)) => {}
            Some(speech_poll_result::State::Draft(draft)) => {
                let fresh = match st.speech.as_mut().filter(|seg| seg.gen == gen) {
                    Some(seg) if seg.last_draft.as_deref() != Some(draft.text.as_str()) => {
                        seg.last_draft = Some(draft.text.clone());
                        true
                    }
                    _ => false,
                };
                if fresh
                    && !send_event(
                        &st,
                        session_event::Event::Draft(pb::SpeechDraft { text: draft.text }),
                    )
                {
                    end_segment(&core, &session, &mut st, gen, None).await;
                    return;
                }
            }
            Some(speech_poll_result::State::FinalResult(fin)) => {
                // 一段语音完成:记音频时长和松开后的等待,给实时率统计(决策 0034)。不含文字。
                if let Some((audio, wait)) = st.speech.as_ref().filter(|seg| seg.gen == gen).and_then(Segment::timing) {
                    handle.note_speech_segment(audio, wait);
                }
                // 词表替换只作用在最终文字上;草稿保持引擎原样,界面据此显示"已校正"。
                let text = core.gateway.correct_speech(&fin.text).text;
                // 导出(决策 0049):只有一个语音引擎,没有选择。
                if core.export.is_some() {
                    let engine = core.gateway.engine_list(crate::Capability::Speech).into_iter().next().unwrap_or_default();
                    let selection = pinshuo_proto::ingest::SpeechSelection::SingleEngine;
                    super::decision_log::speech(&core, selection, &text, &[engine.clone()], None, || {
                        vec![(engine.clone(), fin.text.clone())]
                    });
                }
                if !send_event(
                    &st,
                    session_event::Event::FinalResult(pb::SpeechFinal { text }),
                ) {
                    end_segment(&core, &session, &mut st, gen, None).await;
                    return;
                }
                drop(st);
                // 最终结果已送出:确认后端,然后经收尾结束段。
                ack(&core, &session, gen, link).await;
                return;
            }
            Some(speech_poll_result::State::NoSpeech(_)) => {
                // 先推 no_speech,再经收尾结束段(收尾会取消;后端已结束会话时答复为会话不存在,同样算已释放)。
                send_event(&st, session_event::Event::NoSpeech(pb::SpeechNoSpeech {}));
                end_segment(&core, &session, &mut st, gen, None).await;
                return;
            }
            None => {
                end_segment(
                    &core,
                    &session,
                    &mut st,
                    gen,
                    Some(Failure::internal("后端没有返回结果")),
                )
                .await;
                return;
            }
        }
        drop(st);
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// 起一段语音的音频采集(决策 0045)。起不来返回 `None`;日志只记原因类别,不含音频。
pub(crate) fn start_audio(core: &Core) -> Option<SegmentAudio> {
    let config = AudioConfig::from_gateway(&core.gateway.config().gateway);
    match SegmentAudio::start(&config) {
        Ok(audio) => Some(audio),
        Err(reason) => {
            eprintln!("pinshuo-gateway: 语音音频采集不可用:{reason}");
            None
        }
    }
}

/// 录音期间(段处于 Listening)按 [`LEVEL_INTERVAL`] 读 Gateway 自己采集的电平,明显变化时推送给前端。
/// 和 [`level_task`] 一样只推数值,不含音频,不写日志;段不在录音、事件流断开或段换了就结束。
pub(crate) async fn audio_level_task(session: Arc<Session>, gen: u64) {
    let mut last_sent: Option<f32> = None;
    loop {
        {
            let st = session.state.lock().await;
            let level = match &st.speech {
                Some(seg) if seg.gen == gen && seg.phase == Phase::Listening && !st.closed => {
                    seg.audio.as_ref().map(SegmentAudio::level)
                }
                _ => None,
            };
            let Some(level) = level else {
                return;
            };
            let step = (level.clamp(0.0, 1.0) / LEVEL_STEP).round() * LEVEL_STEP;
            if last_sent.map_or(true, |last| (step - last).abs() >= LEVEL_STEP / 2.0) {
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
        }
        tokio::time::sleep(LEVEL_INTERVAL).await;
    }
}

/// 录音期间(段处于 Listening)按 [`LEVEL_INTERVAL`] 向后端取输入电平,明显变化时推送给前端。
///
/// 尽力而为:任何失败(后端不可达、拒绝、没有电平)都只让这个任务安静地结束,不影响语音段。
/// 为此不经 `BackendHandle::call`:它会在超时和传输失败时把整个语音能力标为不可用,而电平只是个装饰。
/// 只推数值,不含音频;不写日志。
async fn level_task(core: Arc<Core>, session: Arc<Session>, gen: u64, link: Link) {
    let mut last_sent: Option<f32> = None;
    loop {
        {
            let st = session.state.lock().await;
            let listening = matches!(
                &st.speech,
                Some(seg) if seg.gen == gen && seg.phase == Phase::Listening
            ) && !st.closed;
            if !listening {
                return;
            }
        }
        let Ok(handle) = speech_handle_at(&core, Some(link)) else {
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

/// 最终结果送出之后:确认后端,然后经收尾结束段。确认失败时段照样结束(最终结果已经送达),
/// 收尾的取消会再处理后端;取消也失败则记为待取消。
async fn ack(core: &Core, session: &Session, gen: u64, link: Link) {
    let _ = ack_on_engine(core, &session.id, Some(link)).await;
    let mut st = session.state.lock().await;
    end_segment(core, session, &mut st, gen, None).await;
}

async fn ack_on_engine(core: &Core, session_id: &str, held: Option<Link>) -> Result<(), Failure> {
    let handle = speech_handle_at(core, held)?;
    let mut client = handle.client();
    let request = eng::SpeechAckRequest {
        session_id: session_id.to_string(),
    };
    let reply = handle
        .call(client.speech_ack(request))
        .await
        .map_err(call_failure)?
        .into_inner();
    match reply.outcome {
        Some(speech_ack_response::Outcome::Result(())) => Ok(()),
        // 后端已经没有这个会话:引擎已释放,等同于确认成功。
        Some(speech_ack_response::Outcome::Error(error))
            if error.code == ErrorCode::UnknownSession as i32 =>
        {
            Ok(())
        }
        Some(speech_ack_response::Outcome::Error(error)) => Err(engine_failure(error.code)),
        None => Err(Failure::internal("后端没有返回结果")),
    }
}

/// 向后端发出 SpeechCancel。后端没有这个会话(UNKNOWN_SESSION)视为已经取消。
pub(crate) async fn cancel_on_engine(
    core: &Core,
    session_id: &str,
    held: Option<Link>,
) -> Result<(), Failure> {
    let handle = speech_handle_at(core, held)?;
    cancel_with(handle, session_id)
        .await
        .map_err(CancelError::into_failure)
}

/// 取消失败的原因:调用没有到达后端(后端可能正在回来,可以再等),或后端明确拒绝。
pub(crate) enum CancelError {
    Unreachable,
    Refused(Failure),
}

impl CancelError {
    fn into_failure(self) -> Failure {
        match self {
            CancelError::Unreachable => Failure::speech_unavailable(),
            CancelError::Refused(failure) => failure,
        }
    }
}

pub(crate) async fn cancel_with(
    handle: BackendHandle,
    session_id: &str,
) -> Result<(), CancelError> {
    let mut client = handle.client();
    let request = eng::SpeechCancelRequest {
        session_id: session_id.to_string(),
    };
    let reply = handle
        .call(client.speech_cancel(request))
        .await
        .map_err(|_| CancelError::Unreachable)?
        .into_inner();
    match reply.outcome {
        Some(speech_cancel_response::Outcome::Result(())) => Ok(()),
        Some(speech_cancel_response::Outcome::Error(error))
            if error.code == ErrorCode::UnknownSession as i32 =>
        {
            Ok(())
        }
        Some(speech_cancel_response::Outcome::Error(error)) => {
            Err(CancelError::Refused(engine_failure(error.code)))
        }
        None => Err(CancelError::Refused(Failure::internal("后端没有返回结果"))),
    }
}

/// 补做待取消的后端会话(不等待后端重连)。成功则清除待取消标记;失败则保留,下次再做。
/// 语音、取消、释放和拼音调用在使用会话之前都调用它(拼音经 `pinyin::live`)。
pub(crate) async fn settle(core: &Core, st: &mut SessionState, session_id: &str) {
    if !st.speech_needs_cancel {
        return;
    }
    if multi_path(core, st) {
        // 多引擎的段进行中,各通道的引擎本来就持有会话(lane_cancel 是段结束时要取消的清单),
        // 不是待补做的取消:现在取消会把正在录音的会话取消掉。
        if st.speech.is_some() {
            return;
        }
        super::speech_multi::release_lanes(core, session_id, st, Duration::ZERO).await;
        return;
    }
    if cancel_on_engine(core, session_id, None).await.is_ok() {
        st.speech_needs_cancel = false;
    }
}

/// 释放会话在引擎上的语音:收尾(`end_segment`)和 CloseSession 共用的后端步骤。
///
/// 先把会话标为待取消,然后在 [`BACKEND_WAIT`] 之内等后端可达并取消。调用没有到达后端(例如连接刚断开,
/// 网关还拿着旧句柄)时,在同一个上限之内重试;后端明确拒绝时不再重试。取消成功,或后端明确报告
/// 会话不存在,都清除待取消标记;否则标记保留,下次调用前补做。调用方在推出 ENDED 之前调用它。
///
/// `multi` 是这一段走的路径(见 [`multi_path`])。调用方在清掉段之前取得它,之后再问就可能已经变了。
pub(crate) async fn release_on_engine(
    core: &Core,
    session_id: &str,
    st: &mut SessionState,
    multi: bool,
    held: Option<Link>,
) {
    if multi {
        super::speech_multi::release_lanes(core, session_id, st, BACKEND_WAIT).await;
        return;
    }
    st.speech_needs_cancel = true;
    let deadline = Instant::now() + BACKEND_WAIT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let Ok(handle) = handle_within(core, remaining, held).await else {
            return;
        };
        match cancel_with(handle, session_id).await {
            Ok(()) => {
                st.speech_needs_cancel = false;
                return;
            }
            Err(CancelError::Unreachable) if Instant::now() < deadline => {
                tokio::time::sleep(POLL_INTERVAL).await;
            }
            Err(_) => return,
        }
    }
}

// ---------------------------------------------------------------------------
// 辅助
// ---------------------------------------------------------------------------

/// 结束当前段。这是所有结束语音段路径的唯一入口:
/// 1. 清空段(之后段的后台工作发现自己过期并退出);
/// 2. 经 [`release_on_engine`] 在引擎上取消本会话的语音;
/// 3. 推出 speech_error(给出 `failure` 时)和 ENDED。
///
/// 因此,后端可达时,客户端收到 ENDED 时引擎已经释放。段已经不是 `gen` 时什么也不做。
pub(crate) async fn end_segment(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    gen: u64,
    failure: Option<Failure>,
) {
    if !is_current(st, gen) {
        return;
    }
    let multi = multi_path(core, st);
    let held = st.speech.as_ref().map(|segment| segment.link);
    st.speech = None;
    release_on_engine(core, &session.id, st, multi, held).await;
    end(st, failure);
}

/// 这一段语音走多引擎路径吗。段进行中看段自己的路径(`Segment::multi`),不随之后登记的后端改变;
/// 没有段时看当前的引擎列表。
pub(crate) fn multi_path(core: &Core, st: &SessionState) -> bool {
    match &st.speech {
        Some(segment) => segment.multi.is_some(),
        None => super::speech_multi::enabled(core),
    }
}

/// 推出 speech_error(如有)和 ENDED。只能在 [`end_segment`] 的后端收尾之后调用。
fn end(st: &mut SessionState, failure: Option<Failure>) {
    if let Some(failure) = failure {
        send_event(st, session_event::Event::SpeechError(failure.to_proto()));
    }
    emit_phase(st, SpeechPhase::Ended);
}

pub(crate) fn is_current(st: &SessionState, gen: u64) -> bool {
    !st.closed && matches!(&st.speech, Some(seg) if seg.gen == gen)
}

async fn is_active(session: &Session, gen: u64) -> bool {
    let st = session.state.lock().await;
    is_current(&st, gen)
}

pub(crate) fn has_open_stream(st: &SessionState) -> bool {
    matches!(&st.events, Some(tx) if !tx.is_closed())
}

pub(crate) fn send_event(st: &SessionState, event: session_event::Event) -> bool {
    match &st.events {
        Some(tx) => tx.send(event).is_ok(),
        None => false,
    }
}

pub(crate) fn emit_phase(st: &SessionState, phase: SpeechPhase) -> bool {
    send_event(st, session_event::Event::SpeechPhase(phase as i32))
}

fn speech_handle(core: &Core) -> Result<BackendHandle, Failure> {
    speech_handle_at(core, None)
}

/// 语音单后端路径用的后端。有 `held`(段或释放时取得的连接)时用它所在的后端:登记了第二个后端、路由变成多后端之后,
/// 这一段仍在原来的后端上(决策 0035);没有时用当前的路由。
fn speech_handle_at(core: &Core, held: Option<Link>) -> Result<BackendHandle, Failure> {
    let handle = match held {
        Some(link) => core.gateway.backend_at(link, Capability::Speech),
        None => core.gateway.backend_for(Capability::Speech),
    };
    handle.map_err(|_| Failure::speech_unavailable())
}

/// 等待语音后端可达,最多 `limit`。不可达时返回最近一次的失败。
async fn handle_within(core: &Core, limit: Duration, held: Option<Link>) -> Result<BackendHandle, Failure> {
    let deadline = Instant::now() + limit;
    loop {
        match speech_handle_at(core, held) {
            Ok(handle) => return Ok(handle),
            Err(failure) if Instant::now() >= deadline => return Err(failure),
            Err(_) => tokio::time::sleep(POLL_INTERVAL).await,
        }
    }
}

fn still_linked(core: &Core, link: Link) -> bool {
    // 看的是这一段自己的后端(见 `speech_handle_at`),路由变成多后端之后也一样。
    core.gateway.current_link_of(link) == Some(link)
}

/// 经语音后端做一次健康探测。结果不用;它的作用是让传输连接在比较连接之前完成重建。
async fn probe(core: &Core) {
    let Ok(handle) = speech_handle(core) else {
        return;
    };
    let mut client = handle.client();
    let _ = handle
        .call(client.get_health(eng::GetHealthRequest {}))
        .await;
}

fn call_failure(_: CallError) -> Failure {
    Failure::speech_unavailable()
}

/// 引擎的业务错误 → 客户端错误。引擎的说明文字不转发。
pub(crate) fn engine_failure(code: i32) -> Failure {
    match ErrorCode::try_from(code).unwrap_or(ErrorCode::Unspecified) {
        ErrorCode::EngineUnavailable => Failure::speech_unavailable(),
        ErrorCode::EngineHeldByPinyin | ErrorCode::EngineHeldBySpeech => Failure::engine_busy(),
        ErrorCode::SessionSpeechInProgress => Failure::speech_in_progress(),
        ErrorCode::UnknownSession => Failure::speech_lost(),
        ErrorCode::InvalidRequest | ErrorCode::InvalidKey => {
            Failure::invalid_request("后端拒绝了请求参数")
        }
        _ => Failure::internal("后端返回了无法解释的语音结果"),
    }
}
