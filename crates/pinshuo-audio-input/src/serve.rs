//! `SpeechAudio` 流的服务端处理:校验 Gateway 发来的 open、chunk、end,交给后端的 [`AudioStreamHandler`]。
//!
//! 所有声明了 `feature.pinshuo.dev/audio-input` 的后端共用这一份,协议校验不会各写各的:
//! 第一条必须是 `open`,格式只有 16 kHz 16 位单声道,偏移和长度按样本(2 字节)对齐。
//! 反向流(后端到 Gateway)的发送端交给处理者,它在需要重发时发 `replay`,出错时发 gRPC 状态。

use std::pin::Pin;
use std::sync::Arc;

use pinshuo_proto::engine::speech_audio_in::Msg as AudioMsg;
use pinshuo_proto::engine::{AudioFormat, SpeechAudioIn, SpeechAudioOut};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::Stream;
use tonic::{Response, Status, Streaming};

/// 回给 Gateway 的反向流的发送端(只发 `replay`,出错时发 gRPC 状态)。
pub type ReplayTx = mpsc::Sender<Result<SpeechAudioOut, Status>>;

/// `EngineService::SpeechAudioStream` 可以直接用这个类型。
pub type SpeechAudioStream = Pin<Box<dyn Stream<Item = Result<SpeechAudioOut, Status>> + Send + 'static>>;

/// 后端对一条音频流的处理。方法在异步任务里调用,不能阻塞太久。
pub trait AudioStreamHandler: Send + Sync + 'static {
    /// 一条流打开:返回流编号。会话不存在、已有别的流等情况返回原因(会变成 FAILED_PRECONDITION)。
    fn open(&self, session: &str, start_offset: u64, replay: ReplayTx) -> Result<u64, &'static str>;
    /// 一块音频。偏移和长度已经校验过是 2 的倍数。
    fn chunk(&self, session: &str, stream: u64, offset: u64, pcm: Vec<u8>);
    /// Gateway 说这一段到此为止,`total` 是会话里的总字节数。
    fn end(&self, session: &str, stream: u64, total: u64);
    /// 流结束(正常或断开)。
    fn close_stream(&self, session: &str, stream: u64);
}

impl AudioStreamHandler for crate::AudioInput {
    fn open(&self, session: &str, start_offset: u64, replay: ReplayTx) -> Result<u64, &'static str> {
        crate::AudioInput::open(self, session, start_offset, replay)
    }
    fn chunk(&self, session: &str, stream: u64, offset: u64, pcm: Vec<u8>) {
        crate::AudioInput::chunk(self, session, stream, offset, pcm)
    }
    fn end(&self, session: &str, stream: u64, total: u64) {
        crate::AudioInput::end(self, session, stream, total)
    }
    fn close_stream(&self, session: &str, stream: u64) {
        crate::AudioInput::close_stream(self, session, stream)
    }
}

/// 处理一条 `SpeechAudio` 流。返回的就是 gRPC 应答流;校验失败和处理者拒绝都通过它送出 `Status`。
pub fn serve<H: AudioStreamHandler>(
    handler: Arc<H>,
    mut inbound: Streaming<SpeechAudioIn>,
) -> Response<SpeechAudioStream> {
    let (out_tx, out_rx) = mpsc::channel::<Result<SpeechAudioOut, Status>>(8);
    tokio::spawn(async move {
        let reject = |status: Status| {
            let tx = out_tx.clone();
            async move {
                let _ = tx.send(Err(status)).await;
            }
        };
        let open = match inbound.message().await {
            Ok(Some(SpeechAudioIn { msg: Some(AudioMsg::Open(open)) })) => open,
            Ok(None) => return,
            Ok(Some(_)) => return reject(Status::invalid_argument("流的第一条必须是 open")).await,
            Err(_) => return,
        };
        if open.format != AudioFormat::PcmS16le16kMono as i32 {
            return reject(Status::invalid_argument("只支持 16 kHz 16 位单声道 PCM")).await;
        }
        if open.start_offset % 2 != 0 {
            return reject(Status::invalid_argument("偏移必须按样本对齐")).await;
        }
        let session = open.session_id;
        let stream = match handler.open(&session, open.start_offset, out_tx.clone()) {
            Ok(id) => id,
            Err(why) => return reject(Status::failed_precondition(why)).await,
        };
        while let Ok(Some(msg)) = inbound.message().await {
            match msg.msg {
                Some(AudioMsg::Chunk(chunk)) => {
                    if chunk.offset % 2 != 0 || chunk.pcm.len() % 2 != 0 {
                        reject(Status::invalid_argument("偏移和长度必须按样本对齐")).await;
                        break;
                    }
                    handler.chunk(&session, stream, chunk.offset, chunk.pcm);
                }
                Some(AudioMsg::End(end)) => handler.end(&session, stream, end.total),
                // 重复的 open 或空消息:忽略。
                _ => {}
            }
        }
        handler.close_stream(&session, stream);
    });
    Response::new(Box::pin(ReceiverStream::new(out_rx)))
}
