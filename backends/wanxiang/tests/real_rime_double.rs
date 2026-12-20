//! Partial selection in double pinyin on real librime: the remainder is rebuilt from the keys, not from the expanded pinyin (ADR 0063, D4).
//!
//! Uses `tests/data-double/`: a tiny scheme in which the typed code `hc` is the syllable `hao`, so `nihcma` shows `ni hao ma`, as flypy does.
//! Its dictionary is not Wanxiang data. Before the fix, typing the expanded letters of the remainder gave garbage here (the eval measured 0 of 45 on flypy).
//!
//! A separate file: librime can only be started once per process. Requires librime-devel; without it the whole file is not compiled.
//! Run in a container: `backends/wanxiang/tests/run-in-container.sh test`.
#![cfg(pinshuo_rime)]

use std::path::Path;
use std::sync::Arc;

use pinshuo_backend_wanxiang::engine::{Engine, EngineConfig, ReplayMode};
use pinshuo_backend_wanxiang::rime::{Canary, RimeIme, RimeOptions};
use pinshuo_proto::engine::{KeyEvent, PinyinCode, PinyinResult, SelectKey};

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create dir");
    for entry in std::fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("dir entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy file");
        }
    }
}

fn key(engine: &Engine, session: &str, vk: u32) -> PinyinResult {
    engine
        .pinyin_key(session, Some(&KeyEvent { virtual_key: vk, modifiers: None }), 0)
        .expect("key should not be rejected")
}

/// Types the keys of `text` as the frontends send them: virtual-key codes, letters as capitals.
fn type_keys(engine: &Engine, session: &str, text: &str) -> PinyinResult {
    let mut last = None;
    for c in text.chars() {
        last = Some(key(engine, session, c.to_ascii_uppercase() as u32));
    }
    last.expect("at least one key")
}

/// Separators are written differently by each backend; they are removed before comparing preedits.
fn bare(preedit: &str) -> String {
    preedit.replace(['\'', ' '], "")
}

fn texts(result: &PinyinResult) -> Vec<String> {
    result.candidates.as_ref().map(|c| c.texts.clone()).unwrap_or_default()
}

fn position(result: &PinyinResult, text: &str) -> u32 {
    texts(result).iter().position(|t| t == text).unwrap_or_else(|| panic!("{text} should be a candidate")) as u32
}

fn snapshot(result: &PinyinResult) -> u64 {
    result.candidates.as_ref().expect("candidates").snapshot
}

#[test]
fn keystroke_replay_rebuilds_the_remainder_of_a_double_pinyin_composition() {
    let user = tempfile::tempdir().expect("temp dir");
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data-double"), user.path());
    let ime = RimeIme::start(&RimeOptions {
        shared_data_dir: user.path().to_path_buf(),
        user_data_dir: user.path().to_path_buf(),
        schema: "mini_double".to_string(),
        max_candidates: 100,
        log_level: 2,
        full_check: true,
        canary: Some(Canary { keys: "nihc", text: "你好" }),
    })
    .expect("librime should start, select mini_double and pass its check");
    let engine = Engine::new(EngineConfig {
        replay: ReplayMode::Keystrokes,
        ..EngineConfig::default()
    });
    engine.attach(Arc::new(ime));

    // nihcma shows ni hao ma. 你好 uses the keys nihc, so the remainder is the keys ma.
    let typed = type_keys(&engine, "s1", "nihcma");
    assert_eq!(bare(&typed.preedit), "nihaoma", "the preedit is the expanded pinyin of the keys");
    let partial = engine
        .pinyin_select("s1", snapshot(&typed), position(&typed, "你好"), SelectKey::Digit as i32)
        .expect("partial selection");
    assert_eq!(PinyinCode::try_from(partial.code), Ok(PinyinCode::Committed));
    assert_eq!(partial.commit_text, "你好");
    assert_eq!(bare(&partial.preedit), "ma", "the remainder is the keys ma, not the letters of the expanded pinyin");

    // The rebuilt remainder is what a fresh session gives for the same keys.
    let fresh = type_keys(&engine, "fresh-ma", "ma");
    assert_eq!(bare(&partial.preedit), bare(&fresh.preedit));
    assert_eq!(texts(&partial), texts(&fresh), "candidates for the remainder match a fresh session");
    assert_ne!(snapshot(&partial), snapshot(&typed), "the partial selection issues a new snapshot");

    // Two syllables left after the first one: nihcmahc, choosing 你好 leaves mahc (ma hao).
    let two = type_keys(&engine, "s2", "nihcmahc");
    assert_eq!(bare(&two.preedit), "nihaomahao");
    let partial_two = engine
        .pinyin_select("s2", snapshot(&two), position(&two, "你好"), SelectKey::Digit as i32)
        .expect("partial selection of two syllables");
    assert_eq!(partial_two.commit_text, "你好");
    assert_eq!(bare(&partial_two.preedit), "mahao", "the remainder keeps the keys of both syllables that were not chosen");
    let fresh_two = type_keys(&engine, "fresh-mahc", "mahc");
    assert_eq!(bare(&partial_two.preedit), bare(&fresh_two.preedit));
    assert_eq!(texts(&partial_two), texts(&fresh_two));

    // Typing on after the partial selection edits only the remainder: one backspace removes the last key of it (mahc becomes mah).
    let after = key(&engine, "s2", 0x08);
    assert_eq!(bare(&after.preedit), "mah", "backspace after the replay removes the last key of the remainder");
}
