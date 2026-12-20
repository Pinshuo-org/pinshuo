//! Whether "reset plus replay" for streaming segmented input is reliable on real librime (decision 0021, item 4).
//!
//! Segmented input needs to change letters in the middle of a segment. The backend only accepts "append letters, backspace", so changing a segment means `PinyinReset`, then replaying that segment's letters in full.
//! This file verifies that after any dirty state (mistyped letters, a leftover composition, state left by a partial selection), reset plus replay gives a preedit and candidates
//! identical to a brand-new session typing the same letters; after reset the old snapshot is invalid and no composition remains; and it measures the time each replayed letter takes.
//!
//! A separate file: librime can only be started once per process, and each integration test file is a separate process. Requires librime-devel;
//! without it the whole file is not compiled. Run in a container: `backends/wanxiang/tests/run-in-container.sh` (runs all tests).
//! To see timings: in the container, run `cargo test -p pinshuo-backend-wanxiang --test real_rime_replay -- --nocapture`.
#![cfg(pinshuo_rime)]

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use pinshuo_backend_wanxiang::engine::{Engine, EngineConfig};
use pinshuo_backend_wanxiang::rime::{RimeIme, RimeOptions};
use pinshuo_proto::engine::{ErrorCode, KeyEvent, PinyinCode, PinyinResult, SelectKey};

const VK_BACKSPACE: u32 = 0x08;

fn key(engine: &Engine, session: &str, vk: u32) -> PinyinResult {
    engine
        .pinyin_key(
            session,
            Some(&KeyEvent {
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

/// Separators in the preedit (apostrophe or space) are written differently by each backend; they are removed for comparison (0009).
fn bare(preedit: &str) -> String {
    preedit.replace(['\'', ' '], "")
}

fn texts(result: &PinyinResult) -> Vec<String> {
    result
        .candidates
        .as_ref()
        .map(|c| c.texts.clone())
        .unwrap_or_default()
}

fn replay(engine: &Engine, session: &str, letters: &str) -> PinyinResult {
    engine.pinyin_reset(session).expect("reset");
    type_text(engine, session, letters)
}

#[test]
fn reset_and_replay_follow_the_segment_contract() {
    let user = tempfile::tempdir().expect("temp dir");
    for entry in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data"))
        .expect("read test data")
    {
        let entry = entry.expect("dir entry");
        std::fs::copy(entry.path(), user.path().join(entry.file_name())).expect("copy");
    }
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

    // After a dirty state, reset plus replay matches a brand-new session typing directly.
    // (Dirty state: mistyped letters, a longer leftover composition, a composition that was already backspaced.)
    let finals = ["ni", "hao", "nihao", "ma", "nihaoma", "nimahao"];
    let dirt: [&str; 3] = ["nihxo", "mamamama", "zzzz"];
    for (round, target) in finals.iter().enumerate() {
        let fresh_session = format!("fresh-{round}");
        let fresh = type_text(&engine, &fresh_session, target);
        assert_eq!(PinyinCode::try_from(fresh.code), Ok(PinyinCode::Composing));

        for (n, junk) in dirt.iter().enumerate() {
            let session = format!("edit-{round}-{n}");
            let dirty = type_text(&engine, &session, junk);
            let stale_snapshot = dirty.candidates.as_ref().map_or(0, |c| c.snapshot);
            // Backspace two more, creating a "backspaced composition".
            key(&engine, &session, VK_BACKSPACE);
            key(&engine, &session, VK_BACKSPACE);

            let replayed = replay(&engine, &session, target);
            assert_eq!(
                bare(&replayed.preedit),
                bare(&fresh.preedit),
                "{target}:preedit matches"
            );
            assert_eq!(
                texts(&replayed),
                texts(&fresh),
                "{target}:candidates match (dirty state {junk})"
            );
            assert_ne!(
                replayed.candidates.as_ref().map(|c| c.snapshot),
                Some(stale_snapshot),
                "{target}:replay produced a new snapshot"
            );
            if stale_snapshot != 0 {
                let stale = engine
                    .pinyin_select(&session, stale_snapshot, 0, SelectKey::Space as i32)
                    .expect_err("snapshot before reset must be invalidated");
                assert_eq!(stale.code, ErrorCode::StaleSnapshot);
            }
        }
    }

    // After reset there is no composition: backspace returns to the frontend, and selection with the old snapshot is rejected.
    let session = "after-reset";
    type_text(&engine, session, "nihao");
    engine.pinyin_reset(session).expect("reset");
    let backspace = key(&engine, session, VK_BACKSPACE);
    assert_eq!(
        PinyinCode::try_from(backspace.code),
        Ok(PinyinCode::Unhandled),
        "nothing to backspace after reset"
    );

    // Partial selection then reset: the remaining pinyin does not survive, and the replay matches a brand-new session.
    let partial_session = "after-partial";
    let result = type_text(&engine, partial_session, "nihaoma");
    let snapshot = result.candidates.as_ref().expect("candidates").snapshot;
    let index = texts(&result)
        .iter()
        .position(|t| t == "你好")
        .expect("你好 should be a candidate") as u32;
    let partial = engine
        .pinyin_select(partial_session, snapshot, index, SelectKey::Digit as i32)
        .expect("partial selection");
    assert_eq!(bare(&partial.preedit), "ma");
    let replayed = replay(&engine, partial_session, "hao");
    let fresh = type_text(&engine, "fresh-hao", "hao");
    assert_eq!(bare(&replayed.preedit), "hao", "the ma left by partial selection must not linger");
    assert_eq!(texts(&replayed), texts(&fresh));

    // Timing: replaying N letters, one key press each. librime runs in-process, so this only prints and asserts a loose upper bound to guard against regressions.
    for letters in [
        "ni",
        "nihao",
        "nihaonihaonihao",
        "nihaonihaonihaonihaonihao",
    ] {
        let mut samples = Vec::new();
        for n in 0..20 {
            let session = format!("time-{}-{n}", letters.len());
            let started = Instant::now();
            replay(&engine, &session, letters);
            samples.push(started.elapsed());
        }
        samples.sort();
        let median = samples[samples.len() / 2];
        let worst = *samples.last().expect("has samples");
        eprintln!(
            "replaying {:>2} letters: median {:?}, slowest {:?}, about {:?} per letter",
            letters.len(),
            median,
            worst,
            median / letters.len() as u32
        );
        assert!(
            median.as_millis() < 200,
            "replay of {} letters has a median {median:?}, over 200 ms",
            letters.len()
        );
    }
}
