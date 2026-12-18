//! Server-side handling of the `SpeechAudio` stream: validates the open, chunk and end messages from the Gateway, and hands them to the backend's [`AudioStreamHandler`].
//!
//! All backends that declare `feature.pinshuo.dev/audio-input` share this one, so protocol validation is not written separately in each:
//! the first message must be `open`; the format is only 16 kHz 16-bit mono, and offset and length are aligned to samples (2 bytes).
//! The sender of the reverse stream (backend to Gateway) is handed to the handler; it sends `replay` when a resend is needed, and gRPC status on error.

use std::pin::Pin;
use std::sync::Arc;

use pinshuo_proto::engine::speech_audio_in::Msg as AudioMsg;
use pinshuo_proto::engine::{AudioFormat, SpeechAudioIn, SpeechAudioOut};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::Stream;
use tonic::{Response, Status, Streaming};

/// Sender of the reverse stream back to the Gateway (only sends `replay`, and gRPC status on error).
pub type ReplayTx = mpsc::Sender<Result<SpeechAudioOut, Status>>;

/// `EngineService::SpeechAudioStream` can use this type directly.
pub type SpeechAudioStream = Pin<Box<dyn Stream<Item = Result<SpeechAudioOut, Status>> + Send + 'static>>;

/// Handling of one audio stream by the backend. Methods are called in async tasks and must not block for long.
pub trait AudioStreamHandler: Send + Sync + 'static {
    /// A stream is opened: returns the stream ID. Session not found, or another stream already exists, etc. return the reason (becomes FAILED_PRECONDITION).
    fn open(&self, session: &str, start_offset: u64, replay: ReplayTx) -> Result<u64, &'static str>;
    /// One chunk of audio. The offset and length have already been checked to be multiples of 2.
    fn chunk(&self, session: &str, stream: u64, offset: u64, pcm: Vec<u8>);
    /// The Gateway says this segment ends here; `total` is the total number of bytes in the session.
    fn end(&self, session: &str, stream: u64, total: u64);
    /// Stream ended (normally or by disconnect).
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

/// Handles one `SpeechAudio` stream. Returns the gRPC response stream; validation failures and handler rejections both send a `Status` through it.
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
            Ok(Some(_)) => return reject(Status::invalid_argument("the first message of the stream must be open")).await,
            Err(_) => return,
        };
        if open.format != AudioFormat::PcmS16le16kMono as i32 {
            return reject(Status::invalid_argument("only 16 kHz 16-bit mono PCM is supported")).await;
        }
        if open.start_offset % 2 != 0 {
            return reject(Status::invalid_argument("offset must be sample-aligned")).await;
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
                        reject(Status::invalid_argument("offset and length must be sample-aligned")).await;
                        break;
                    }
                    handler.chunk(&session, stream, chunk.offset, chunk.pcm);
                }
                Some(AudioMsg::End(end)) => handler.end(&session, stream, end.total),
                // Duplicate open or empty message: ignored.
                _ => {}
            }
        }
        handler.close_stream(&session, stream);
    });
    Response::new(Box::pin(ReceiverStream::new(out_rx)))
}
