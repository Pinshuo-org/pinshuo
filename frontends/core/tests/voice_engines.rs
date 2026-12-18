//! The engine preference (the engine switch from decision 0007) is re-read on every press. The source is the environment variable `PINSHUO_SPEECH_ENGINES` or the config file `speech-engines`.
//! Corresponds to C++ `voice-core-harness.cpp`: speech-engines-file, speech-engines-env, speech-engines-parse, voice-key-name.
//!
//! The environment variable is shared by the whole process, so these scenarios run in order inside one `#[test]`, and no other test in this binary that reads them is included.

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

/// The engine preference carried by the index-th SpeechPress.
fn engines_of_press(r: &Rig, index: usize) -> Vec<String> {
    let presses = r.calls_named("SpeechPress");
    match presses.get(index) {
        Some(call) => call.speech_engines.clone(),
        None => strings(&["<missing press>"]),
    }
}

/// A failed press still sends a SpeechPress, so the preference each one carries is observed through failed presses; a new press only starts after release.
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

// File: re-read on every press; a change takes effect on the next press. With no file, no preference is sent.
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

// A non-empty environment variable takes precedence over the file; an environment variable with only separators counts as absent and falls back to the file.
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

// Parsing: separated by commas, plus signs, or whitespace; trims both ends, drops empty items, de-duplicates by first occurrence; unknown ids are kept as they are.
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

// The key name for "hold to speak": when the environment variable is non-empty only it is read (even if invalid, the frontend falls back); otherwise the first word of the config file voice-key is read; if neither, an empty string.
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

    // Changes during long-running use: re-read only after an interval, and reported only when the name changes.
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

// Changing the suffix within the same session takes effect on the next commit. Drafts and empty results must not carry the suffix.
fn voice_suffix(config: &Path) {
    let dir = config.join("pinshuo");
    let r = Rig::new();
    push_open_session(&r.gw, "core-suffix");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    assert!(r.voice.pressed());
    write(&dir, "voice-suffix-enabled", "on\n");
    write(&dir, "voice-suffix-text", " 这段信息来自于语音识别 \n");
    r.gw.push_event(ev_draft("你好"));
    assert!(r.pump_until(|| r.host.preedit() == "你好"));
    assert!(r.voice.released());
    r.gw.push_event(ev_final(""));
    r.gw.push_event(ev_final("你好。"));
    assert!(r.pump_until(|| !r.host.commits().is_empty()));
    assert_eq!(r.host.commits(), ["你好。（这段信息来自于语音识别）"]);
    assert!(!r.host.log_contains("这段信息"));

    write(&dir, "voice-suffix-enabled", "off");
    r.gw.push_event(ev_final("关闭"));
    assert!(r.pump_until(|| r.host.commits().len() == 2));
    write(&dir, "voice-suffix-enabled", "on");
    write(&dir, "voice-suffix-text", "　 \n");
    r.gw.push_event(ev_final("空白"));
    assert!(r.pump_until(|| r.host.commits().len() == 3));
    remove(&dir, "voice-suffix-text");
    r.gw.push_event(ev_final("缺失"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()));
    assert_eq!(&r.host.commits()[1..], ["关闭", "空白", "缺失"]);
}

// Suffix blocklist: if the current program is on the list no suffix is appended (matching is case-insensitive and whole-string equal); if the program identifier cannot be obtained or the list is empty, the suffix is appended as usual; it overrides the switch and the temporary override.
fn voice_suffix_blacklist(config: &Path) {
    let dir = config.join("pinshuo");
    let r = Rig::new();
    push_open_session(&r.gw, "core-suffix-blacklist");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    assert!(r.voice.pressed());
    write(&dir, "voice-suffix-enabled", "on\n");
    write(&dir, "voice-suffix-text", "语音");
    write(&dir, "voice-suffix-blacklist", "telegram, QQ\n");

    // On the list (case-insensitive): no suffix.
    *r.host.program.borrow_mut() = Some("qq".to_string());
    r.gw.push_event(ev_final("甲"));
    assert!(r.pump_until(|| r.host.commits().len() == 1));
    // Not on the list: suffix added.
    *r.host.program.borrow_mut() = Some("org.kde.kate".to_string());
    r.gw.push_event(ev_final("乙"));
    assert!(r.pump_until(|| r.host.commits().len() == 2));
    // Program identifier unavailable: suffix added.
    *r.host.program.borrow_mut() = None;
    r.gw.push_event(ev_final("丙"));
    assert!(r.pump_until(|| r.host.commits().len() == 3));
    // Removed from the list: a program that was on it gets the suffix too.
    remove(&dir, "voice-suffix-blacklist");
    *r.host.program.borrow_mut() = Some("qq".to_string());
    r.gw.push_event(ev_final("丁"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()));
    assert_eq!(r.host.commits(), ["甲", "乙（语音）", "丙（语音）", "丁（语音）"]);
    assert!(!r.host.log_contains("qq"));
}

// The temporary override written by the toolbar "tail" button: overrides the switch in settings; deleting it returns to settings. The override file lives in the runtime directory.
fn voice_suffix_override(config: &Path, runtime: &Path) {
    let dir = config.join("pinshuo");
    let override_dir = runtime.join("pinshuo");
    fs::create_dir_all(&override_dir).unwrap();
    let override_file = override_dir.join("voice-suffix-override");
    let r = Rig::new();
    push_open_session(&r.gw, "core-suffix-override");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    assert!(r.voice.pressed());
    write(&dir, "voice-suffix-text", "语音");

    // Setting off, temporarily on: suffix added.
    write(&dir, "voice-suffix-enabled", "off");
    write(&override_dir, "voice-suffix-override", "on\n");
    r.gw.push_event(ev_final("甲"));
    assert!(r.pump_until(|| r.host.commits().len() == 1));
    // Setting on, temporarily off: no suffix.
    write(&dir, "voice-suffix-enabled", "on");
    write(&override_dir, "voice-suffix-override", "off\n");
    r.gw.push_event(ev_final("乙"));
    assert!(r.pump_until(|| r.host.commits().len() == 2));
    // Override removed: back to settings (on).
    std::fs::remove_file(&override_file).unwrap();
    r.gw.push_event(ev_final("丙"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()));
    assert_eq!(r.host.commits(), ["甲（语音）", "乙", "丙（语音）"]);
}

#[test]
fn speech_engine_preference_voice_key_and_suffix() {
    let config = tempfile::tempdir().unwrap();
    fs::create_dir_all(config.path().join("pinshuo")).unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    // The runtime directory also points at a temp directory: the temporary suffix override lives there, and must not read the one that really exists on the developer machine.
    let runtime = tempfile::tempdir().unwrap();
    std::env::set_var("XDG_RUNTIME_DIR", runtime.path());
    std::env::remove_var("PINSHUO_SPEECH_ENGINES");
    std::env::remove_var("PINSHUO_VOICE_KEY");

    speech_engines_file(config.path());
    speech_engines_env(config.path());
    speech_engines_parse();
    voice_key_name(config.path());
    voice_suffix(config.path());
    voice_suffix_override(config.path(), runtime.path());
    voice_suffix_blacklist(config.path());
}
