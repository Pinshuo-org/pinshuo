//! 输入电平(音量条的数据来源)。
//!
//! 识别服务自己录音,不向外报告音量,桥接协议里也没有这个字段。所以电平来自另一个独立的读者:
//! 录音期间起一个子进程(容器里默认是 `parec`,经挂进来的 PulseAudio 或 PipeWire 套接字读同一个麦克风,
//! 声音服务允许多个读者),按固定大小的块读 16 位小端单声道原始音频,取每块的峰值换算成 0 到 1。
//!
//! - 只保留最近一个数。音频样本不落盘、不转发、不写日志;这里读到的字节算完峰值就丢。
//! - 子进程随语音会话开始、随会话结束(`LevelMeter` 被丢弃时杀掉并回收)。拿不到子进程(命令不存在、套接字不通)
//!   不影响识别:该会话没有电平,`SpeechLevel` 返回 ENGINE_UNAVAILABLE。
//! - 这个读者与引擎读的是同一个麦克风,但它不保证与引擎听到的完全一致(例如引擎自己的增益);
//!   它只用来画音量条,不能用来判断有没有说话。

use std::ffi::OsString;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

/// 一次读多少字节。16 位单声道 8 kHz 下 640 字节是 40 毫秒,足够让音量条平滑。
const CHUNK_BYTES: usize = 640;

/// 一个会话的电平读者。丢弃时杀掉子进程并中止读取任务。
pub(crate) struct LevelMeter {
    latest: Arc<AtomicU32>,
    task: JoinHandle<()>,
    // 持有子进程只是为了 kill_on_drop;读取任务拿走了它的 stdout。
    _child: Child,
}

impl std::fmt::Debug for LevelMeter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LevelMeter").finish_non_exhaustive()
    }
}

impl LevelMeter {
    /// 启动读者。命令是"程序 参数…",标准输出是原始 s16le 单声道音频。起不来返回 `None`。
    pub(crate) fn spawn(command: &[OsString]) -> Option<Self> {
        let (program, args) = command.split_first()?;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?;
        let latest = Arc::new(AtomicU32::new(0f32.to_bits()));
        let sink = Arc::clone(&latest);
        let task = tokio::spawn(async move {
            let mut buf = vec![0u8; CHUNK_BYTES];
            loop {
                // 读满一块再算;读到结尾(子进程退出)就停,电平停在最后一个值上之后归零。
                if stdout.read_exact(&mut buf).await.is_err() {
                    sink.store(0f32.to_bits(), Ordering::Relaxed);
                    return;
                }
                sink.store(level_of(&buf).to_bits(), Ordering::Relaxed);
            }
        });
        Some(Self {
            latest,
            task,
            _child: child,
        })
    }

    /// 最近一块的电平,0 到 1。
    pub(crate) fn level(&self) -> f32 {
        f32::from_bits(self.latest.load(Ordering::Relaxed))
    }
}

impl Drop for LevelMeter {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// 一块 s16le 样本的电平:峰值除以满幅,再开平方做感知换算(人耳对响度近似对数,
/// 线性峰值会让普通说话只占音量条很小一段),限在 0 到 1。
pub(crate) fn level_of(chunk: &[u8]) -> f32 {
    let peak = chunk
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs())
        .max()
        .unwrap_or(0);
    (peak as f32 / 32768.0).sqrt().clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(values: &[i16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn silence_is_zero_and_full_scale_is_one() {
        assert_eq!(level_of(&samples(&[0, 0, 0])), 0.0);
        assert_eq!(level_of(&samples(&[i16::MIN])), 1.0);
        assert_eq!(level_of(&samples(&[i16::MAX])).round(), 1.0);
    }

    #[test]
    fn the_peak_decides_not_the_last_sample() {
        let a = level_of(&samples(&[100, -8192, 50, 3]));
        assert!((a - 0.5).abs() < 0.01, "{a}");
    }

    #[test]
    fn an_empty_or_odd_chunk_does_not_panic() {
        assert_eq!(level_of(&[]), 0.0);
        assert_eq!(level_of(&[0x12]), 0.0);
    }
}
