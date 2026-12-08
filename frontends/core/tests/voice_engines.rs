//! 引擎偏好(决策 0007 的引擎切换)随每次按下重读:来源是环境变量 `PINSHUO_SPEECH_ENGINES` 或配置文件 `speech-engines`。
//! 对应 C++ `voice-core-harness.cpp` 的 speech-engines-file、speech-engines-env、speech-engines-parse、voice-key-name。
//!
//! 环境变量是整个进程共用的,所以这几个场景放在一个 `#[test]` 里顺序执行,这个测试二进制里也不放别的会读它们的测试。

mod common;
#[path = "common/voice_rig.rs"]
mod voice_rig;

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use pinshuo_frontend_core::speech_engines::parse_speech_engines;
use pinshuo_frontend_core::voice_key::{read_voice_key_name, VoiceKeyWatcher};
use pinshuo_proto::client as pb;
use voice_rig::*;

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn write(dir: &Path, name: &str, text: &str) {
    fs::write(dir.join(name), text).unwrap();
}

fn remove(dir: &Path, name: &str) {
    let _ = fs::remove_file(dir.join(name));
}

/// 第 index 次 SpeechPress 带来的引擎偏好。
fn engines_of_press(r: &Rig, index: usize) -> Vec<String> {
    let presses = r.calls_named("SpeechPress");
    match presses.get(index) {
        Some(call) => call.speech_engines.clone(),
        None => strings(&["<missing press>"]),
    }
}

/// 按下失败也会送出 SpeechPress,所以用失败的按下来观察每次带的偏好;松开后再按才是新的一次按下。
fn press_and_release(r: &Rig) {
    r.voice.pressed();
    r.voice.released();
}

fn push_three_failed_presses(r: &Rig, session: &str) {
    push_open_session(&r.gw, session);
    for _ in 0..3 {
        push_speech_press_err(&r.gw, pb::ClientErrorCode::CapabilityUnavailable);
    }
    push_close_session(&r.gw);
}

// 文件:每次按下重读,改了下一次就生效;没有文件时不带偏好。
fn speech_engines_file(config: &Path) {
    let dir = config.join("pinshuo");
    let r = Rig::new();
    write(&dir, "speech-engines", "doubao,sensevoice\n");
    push_three_failed_presses(&r, "core-engines-file");

    press_and_release(&r);
    assert_eq!(engines_of_press(&r, 0), strings(&["doubao", "sensevoice"]), "the press carries the engines from the file");
    write(&dir, "speech-engines", "xunfei + azure");
    press_and_release(&r);
    assert_eq!(engines_of_press(&r, 1), strings(&["xunfei", "azure"]), "the next press re-reads the file");
    remove(&dir, "speech-engines");
    press_and_release(&r);
    assert!(engines_of_press(&r, 2).is_empty(), "without a file the press carries no preference");
}

// 环境变量非空时优先于文件;环境变量只有分隔符时当作没有,回到文件。
fn speech_engines_env(config: &Path) {
    let dir = config.join("pinshuo");
    let r = Rig::new();
    write(&dir, "speech-engines", "doubao");
    push_three_failed_presses(&r, "core-engines-env");

    std::env::set_var("PINSHUO_SPEECH_ENGINES", "sensevoice, azure");
    press_and_release(&r);
    assert_eq!(engines_of_press(&r, 0), strings(&["sensevoice", "azure"]), "the environment variable overrides the file");
    std::env::set_var("PINSHUO_SPEECH_ENGINES", " , ");
    press_and_release(&r);
    assert_eq!(engines_of_press(&r, 1), strings(&["doubao"]), "an environment variable with no ids falls back to the file");
    std::env::remove_var("PINSHUO_SPEECH_ENGINES");
    remove(&dir, "speech-engines");
}

// 解析:逗号、加号、空白分隔,去两端空白,丢空项,按首次出现去重;不认识的 id 原样保留。
fn speech_engines_parse() {
    assert_eq!(
        parse_speech_engines("doubao, sensevoice+doubao\txunfei\n,, +"),
        strings(&["doubao", "sensevoice", "xunfei"]),
        "ids are split, trimmed and de-duplicated in order"
    );
    assert_eq!(
        parse_speech_engines("local, doubao+sensevoice"),
        strings(&["sensevoice", "doubao"]),
        "the old name local reads as sensevoice and de-duplicates with the new name"
    );
    assert!(parse_speech_engines("  ").is_empty(), "blank text has no ids");
    assert_eq!(parse_speech_engines("my-custom_backend"), strings(&["my-custom_backend"]), "an unknown id is kept as written");
}

// "按住说话"的键名:环境变量非空时只看它(哪怕无效,由前端回退),否则读配置文件 voice-key 的第一个词,都没有是空串。
fn voice_key_name(config: &Path) {
    let dir = config.join("pinshuo");
    std::env::remove_var("PINSHUO_VOICE_KEY");
    remove(&dir, "voice-key");
    let (name, from_env) = read_voice_key_name();
    assert!(name.is_empty() && !from_env, "without env or file there is no key name");
    write(&dir, "voice-key", "  Pause  extra\n");
    assert_eq!(read_voice_key_name(), ("Pause".to_string(), false), "the file gives the first word");
    std::env::set_var("PINSHUO_VOICE_KEY", "Shift_R");
    assert_eq!(read_voice_key_name(), ("Shift_R".to_string(), true), "the environment variable overrides the file");
    std::env::set_var("PINSHUO_VOICE_KEY", "   ");
    assert_eq!(read_voice_key_name(), ("Pause".to_string(), false), "a blank environment variable falls back to the file");
    std::env::remove_var("PINSHUO_VOICE_KEY");
    remove(&dir, "voice-key");

    // 长期运行时的变化:隔一个间隔才重读,名字变了才报告。
    let mut watcher = VoiceKeyWatcher::new();
    let t0 = Instant::now();
    let read = || read_voice_key_name();
    assert_eq!(watcher.changed_at(t0, read), Some(String::new()), "the first call reports the starting name");
    write(&dir, "voice-key", "Pause\n");
    assert_eq!(watcher.changed_at(t0 + Duration::from_millis(200), read), None, "no re-read inside the interval");
    assert_eq!(watcher.changed_at(t0 + Duration::from_millis(1100), read), Some("Pause".to_string()), "a change shows up after the interval");
    assert_eq!(watcher.changed_at(t0 + Duration::from_millis(2300), read), None, "an unchanged name is not reported again");
    remove(&dir, "voice-key");
    assert_eq!(
        watcher.changed_at(t0 + Duration::from_millis(3500), read),
        Some(String::new()),
        "removing the file is a change back to the default"
    );
}

#[test]
fn speech_engine_preference_and_voice_key_name() {
    let config = tempfile::tempdir().unwrap();
    fs::create_dir_all(config.path().join("pinshuo")).unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    std::env::remove_var("PINSHUO_SPEECH_ENGINES");
    std::env::remove_var("PINSHUO_VOICE_KEY");

    speech_engines_file(config.path());
    speech_engines_env(config.path());
    speech_engines_parse();
    voice_key_name(config.path());
}
