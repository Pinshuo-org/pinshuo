//! Integration tests against real librime (requires librime-devel; without it the whole file is not compiled).
//!
//! Uses the minimal scheme `mini` from `tests/data/`, not Wanxiang data. Verifies how the backend uses librime:
//! deployment, key presses, the full candidate table, partial selection committing on the spot, Enter committing raw pinyin, Esc, and independent sessions.
//!
//! librime can only be started once per process, so all scenarios run in sequence in one test function.
//! Run in a container: `backends/wanxiang/tests/run-in-container.sh`.
#![cfg(pinshuo_rime)]

use std::path::Path;
use std::sync::Arc;

use pinshuo_backend_wanxiang::engine::{Engine, EngineConfig, Health};
use pinshuo_backend_wanxiang::rime::{RimeIme, RimeOptions};
use pinshuo_proto::engine::{PinyinCode, PinyinResult, SelectKey};

const VK_BACKSPACE: u32 = 0x08;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;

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
        .pinyin_key(
            session,
            Some(&pinshuo_proto::engine::KeyEvent {
                virtual_key: vk,
                modifiers: None,
            }),
            0,
        )
        .expect("key should not be rejected")
}

fn type_text(engine: &Engine, session: &str, text: &str) -> PinyinResult {
    let mut last = None;
    for c in text.chars() {
        last = Some(key(engine, session, c.to_ascii_uppercase() as u32));
    }
    last.expect("at least one letter")
}

fn code(result: &PinyinResult) -> PinyinCode {
    PinyinCode::try_from(result.code).expect("known result code")
}

fn texts(result: &PinyinResult) -> Vec<String> {
    result.candidates.as_ref().expect("should carry candidates").texts.clone()
}

fn position(result: &PinyinResult, text: &str) -> u32 {
    texts(result)
        .iter()
        .position(|t| t == text)
        .unwrap_or_else(|| panic!("candidates should contain {text}, got {:?}", texts(result))) as u32
}

fn snapshot(result: &PinyinResult) -> u64 {
    result.candidates.as_ref().expect("should carry candidates").snapshot
}

/// librime's preedit has spaces between syllables ("ni hao"); they are removed for comparison.
/// Removes syllable separators (apostrophes; librime uses spaces, and the backend has replaced them with apostrophes).
fn bare(preedit: &str) -> String {
    preedit.replace(['\'', ' '], "")
}

#[test]
fn real_librime_follows_the_protocol() {
    let user = tempfile::tempdir().expect("temp dir");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data"),
        user.path(),
    );
    let ime = RimeIme::start(&RimeOptions {
        shared_data_dir: user.path().to_path_buf(),
        user_data_dir: user.path().to_path_buf(),
        schema: "mini".to_string(),
        max_candidates: 100,
        log_level: 2,
        full_check: true,
        canary: None,
    })
    .expect("librime should start and select scheme mini");

    let engine = Engine::new(EngineConfig::default());
    engine.attach(Arc::new(ime));
    assert_eq!(engine.health_state(), Health::Ready);

    // 0. The capability declaration carries the input-method software version: the version librime itself reports, and the version in the scheme and dictionary file headers (only one is written when they are the same).
    let caps = engine.capabilities();
    let version = caps.software_version().expect("should report the librime version");
    assert!(version.starts_with("librime "), "{version}");
    assert_eq!(caps.software_data_version(), Some("0.1"));
    assert_eq!(caps.software_source(), Some("librime-api,schema-yaml"));
    assert_eq!(caps.validate(), vec![]);

    // 1. Letter combination; the top candidate is a phrase.
    let result = type_text(&engine, "s1", "nihao");
    assert_eq!(code(&result), PinyinCode::Composing);
    assert_eq!(bare(&result.preedit), "nihao");
    assert!(!result.preedit.contains(' '), "syllables are separated by apostrophes, not spaces:{:?}", result.preedit);
    assert_eq!(texts(&result)[0], "你好", "the phrase has the highest weight, so it ranks first");
    assert!(texts(&result).contains(&"你".to_string()), "single-character candidates too");

    // 2. Select the top candidate: commit the whole string.
    let index = position(&result, "你好");
    let committed = engine
        .pinyin_select("s1", snapshot(&result), index, SelectKey::Space as i32)
        .expect("selection");
    assert_eq!(code(&committed), PinyinCode::Committed);
    assert_eq!(committed.commit_text, "你好");
    assert!(committed.candidates.is_none());

    // 3. Partial selection: select "你好" (consumes ni hao), leaving ma. librime keeps the chosen text in the composition itself,
    //    the backend takes it out and commits it on the spot, and replays the remaining pinyin into a clean composition: COMMITTED plus a pinyin-only preedit.
    let result = type_text(&engine, "s1", "nihaoma");
    // The candidates say how much of the input they consume (decision 0009; inferred, as librime's C API does not report it): "你好" takes "ni'hao'" (7 bytes), a whole-input candidate is 0.
    let lens = &result.candidates.as_ref().expect("candidates").consumed_lens;
    assert_eq!(lens.len(), texts(&result).len(), "one entry per candidate when any is inferred");
    assert_eq!(lens[position(&result, "你好") as usize], 7);
    for (text, len) in texts(&result).iter().zip(lens) {
        let chars = text.chars().count();
        assert_eq!(*len, match chars { 1 => 3, 2 => 7, _ => 0 }, "{chars}-character candidate");
    }
    let index = position(&result, "你好");
    let partial = engine
        .pinyin_select("s1", snapshot(&result), index, SelectKey::Digit as i32)
        .expect("partial selection");
    assert_eq!(code(&partial), PinyinCode::Committed, "partial selection commits on the spot, as the protocol requires");
    assert_eq!(partial.commit_text, "你好");
    assert_eq!(bare(&partial.preedit), "ma", "preedit has only the remaining pinyin");
    assert!(
        partial.preedit.bytes().all(|b| b.is_ascii_alphabetic() || b == b'\''),
        "preedit has only letters and apostrophes: {:?}",
        partial.preedit
    );
    assert!(texts(&partial).contains(&"吗".to_string()));
    assert_ne!(snapshot(&partial), snapshot(&result), "partial selection issues a new snapshot");

    // 4. Backspace only changes the remaining pinyin; it does not undo the committed selection.
    let shorter = key(&engine, "s1", VK_BACKSPACE);
    assert_eq!(code(&shorter), PinyinCode::Composing);
    assert_eq!(bare(&shorter.preedit), "m");
    assert_eq!(code(&key(&engine, "s1", VK_BACKSPACE)), PinyinCode::Cancelled);

    // 5. Again, select the last segment: commit the remaining text; the composition ends.
    let result = type_text(&engine, "s1", "nihaoma");
    let partial = engine
        .pinyin_select("s1", snapshot(&result), position(&result, "你好"), SelectKey::Space as i32)
        .expect("partial selection again");
    let done = engine
        .pinyin_select("s1", snapshot(&partial), position(&partial, "吗"), SelectKey::Space as i32)
        .expect("select last segment");
    assert_eq!(code(&done), PinyinCode::Committed);
    assert_eq!(done.commit_text, "吗");
    assert!(done.candidates.is_none());

    // 6. Enter commits the raw pinyin.
    type_text(&engine, "s1", "nihao");
    let raw = key(&engine, "s1", VK_RETURN);
    assert_eq!(code(&raw), PinyinCode::Committed);
    assert_eq!(raw.commit_text, "nihao");

    // 7. Esc cancels; with no composition, Esc and space are not handled.
    type_text(&engine, "s1", "ni");
    assert_eq!(code(&key(&engine, "s1", VK_ESCAPE)), PinyinCode::Cancelled);
    assert_eq!(code(&key(&engine, "s1", VK_ESCAPE)), PinyinCode::Unhandled);
    assert_eq!(code(&key(&engine, "s1", VK_SPACE)), PinyinCode::Unhandled);

    // 8. Backspace down to empty: cancelled.
    type_text(&engine, "s1", "n");
    assert_eq!(code(&key(&engine, "s1", VK_BACKSPACE)), PinyinCode::Cancelled);

    // 9. Two sessions compose at the same time, unaffected by each other.
    let a = type_text(&engine, "A", "ni");
    let b = type_text(&engine, "B", "hao");
    assert_eq!(bare(&a.preedit), "ni");
    assert_eq!(bare(&b.preedit), "hao");
    let done_a = engine
        .pinyin_select("A", snapshot(&a), position(&a, "你"), SelectKey::Space as i32)
        .expect("A selection");
    assert_eq!(done_a.commit_text, "你");
    let done_b = engine
        .pinyin_select("B", snapshot(&b), position(&b, "好"), SelectKey::Space as i32)
        .expect("B selection");
    assert_eq!(done_b.commit_text, "好");

    // 10. Reset: snapshots become invalid; can start again.
    let typed = type_text(&engine, "s1", "ni");
    engine.pinyin_reset("s1").expect("reset");
    let stale = engine
        .pinyin_select("s1", snapshot(&typed), 0, SelectKey::Space as i32)
        .expect_err("snapshot invalid after reset");
    assert_eq!(stale.code, pinshuo_proto::engine::ErrorCode::StaleSnapshot);
    assert_eq!(bare(&type_text(&engine, "s1", "hao").preedit), "hao");
}
