//! Apple's recognizer on this Mac as one more engine beside the Gateway's (decision 0093), switched on by the setting `mac-voice-engine` = `apple`.
//!
//! Privacy: the audio goes to the helper process through a pipe; neither it nor the text is written or logged.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pinshuo_frontend_core::config_files::read_config_file;
use pinshuo_frontend_core::voice::OwnEngine;

/// The helper built by `scripts/bundle.sh`, next to the input method's binary.
const HELPER: &str = "pinshuo-apple-speech";
/// The first run may download Apple's language model; after that a recording takes well under a second.
const HELPER_LIMIT: Duration = Duration::from_secs(30);

/// The lane, when the setting asks for it. Read on every press, like the other settings.
pub fn engine_from_setting() -> Option<OwnEngine> {
    read_config_file("mac-voice-engine")
        .is_some_and(|value| value.trim() == "apple")
        .then(|| OwnEngine { id: "apple".into(), recognize: Arc::new(run_helper) })
}

/// Runs the helper once: PCM on its stdin, the text on its stdout.
fn run_helper(pcm: &[u8]) -> Result<String, String> {
    let path = std::env::current_exe().map_err(|e| e.to_string())?.with_file_name(HELPER);
    let mut child = Command::new(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("helper not started: {}", e.kind()))?;
    // The helper reads all of its input before it writes anything, so writing first cannot deadlock.
    child.stdin.take().ok_or("no stdin")?.write_all(pcm).map_err(|e| format!("write: {}", e.kind()))?;
    let started = Instant::now();
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if started.elapsed() > HELPER_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            return Err("helper timed out".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("helper {status}"));
    }
    let mut text = String::new();
    child.stdout.take().ok_or("no stdout")?.read_to_string(&mut text).map_err(|e| format!("read: {}", e.kind()))?;
    Ok(text.trim().to_owned())
}
