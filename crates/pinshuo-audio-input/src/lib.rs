//! 引擎后端接收 Gateway 推来的音频(pinshuo 决策 0045,可选特性 `feature.pinshuo.dev/audio-input`)的共用部分。
//!
//! - [`serve`]:`SpeechAudio` 流的校验和分发,后端实现 [`AudioStreamHandler`] 即可。
//! - [`Assembler`]:按字节偏移去重、重排,只往外给连续的音频。
//! - [`AudioInput`]:把整理好的音频以实时速度写进虚拟麦克风(`pacat` 写 PulseAudio null-sink),
//!   并在需要时向 Gateway 要求重发(搜狗、豆包用)。
//!
//! 音频只在内存里,不落盘,不写日志。

mod serve;
mod virtual_mic;

pub use serve::{serve, AudioStreamHandler, ReplayTx, SpeechAudioStream};
pub use virtual_mic::*;
