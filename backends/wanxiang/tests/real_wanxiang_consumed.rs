//! How right is the inferred `consumed_lens` on a real scheme (ADR 0010 addendum)? Selects each of the first candidates of real inputs and compares what the candidate was said to consume
//! with what the selection really consumed (the letters that went away from the pre-edit).
//!
//! Needs a copy of a real scheme's data and a file of inputs, so it runs only when `PINSHUO_REAL_RIME_DIR` is set (a writable copy: librime writes to it, and it learns the picked words) and
//! `PINSHUO_REAL_RIME_CORPUS` names a corpus JSONL (`{"letters":"..."}` per line); `PINSHUO_REAL_RIME_SCHEMA` is the scheme id (default `wanxiang`), `PINSHUO_REAL_RIME_LIMIT` the number of inputs
//! (default 100). It prints counts only, never an input or a candidate. A separate file: librime can only be started once per process. Requires librime-devel.
#![cfg(pinshuo_rime)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use pinshuo_backend_wanxiang::engine::{Engine, EngineConfig, ReplayMode};
use pinshuo_backend_wanxiang::rime::{RimeIme, RimeOptions};
use pinshuo_proto::engine::{KeyEvent, PinyinCode, PinyinResult, SelectKey};

fn key(engine: &Engine, vk: u32) -> PinyinResult {
    engine.pinyin_key("s", Some(&KeyEvent { virtual_key: vk, modifiers: None }), 0).expect("key")
}

fn type_keys(engine: &Engine, text: &str) -> PinyinResult {
    let mut last = None;
    for c in text.chars() {
        last = Some(key(engine, c.to_ascii_uppercase() as u32));
    }
    last.expect("a key")
}

fn letters(text: &str) -> usize {
    text.chars().filter(|c| c.is_ascii_alphabetic()).count()
}

#[test]
fn inferred_consumed_lens_against_what_a_selection_really_consumes() {
    let (Some(dir), Some(corpus)) = (std::env::var_os("PINSHUO_REAL_RIME_DIR"), std::env::var_os("PINSHUO_REAL_RIME_CORPUS")) else {
        eprintln!("skipped: PINSHUO_REAL_RIME_DIR and PINSHUO_REAL_RIME_CORPUS are not set");
        return;
    };
    let dir = PathBuf::from(dir);
    let schema = std::env::var("PINSHUO_REAL_RIME_SCHEMA").unwrap_or_else(|_| "wanxiang".to_string());
    let limit: usize = std::env::var("PINSHUO_REAL_RIME_LIMIT").ok().and_then(|v| v.parse().ok()).unwrap_or(100);
    let ime = RimeIme::start(&RimeOptions {
        shared_data_dir: dir.clone(),
        user_data_dir: dir,
        schema: schema.clone(),
        max_candidates: 100,
        log_level: 2,
        full_check: false,
        canary: None,
    })
    .expect("librime should start on the copy of the scheme");
    let engine = Engine::new(EngineConfig { replay: ReplayMode::for_schema(&schema), ..EngineConfig::default() });
    engine.attach(Arc::new(ime));

    let inputs: Vec<String> = std::fs::read_to_string(corpus)
        .expect("corpus")
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| v["letters"].as_str().map(str::to_string))
        .take(limit)
        .collect();

    // (said whole, really whole), (said whole, really partial), (said n, really n), (said n, really other), and how many were whole.
    // Why the misses and the wrong ones: shape only, never text. Keys: (kind, characters minus syllables, syllables the selection really consumed minus characters).
    let mut shapes: BTreeMap<String, usize> = BTreeMap::new();
    let (mut whole_ok, mut missed, mut right, mut wrong, mut total) = (0usize, 0usize, 0usize, 0usize, 0usize);
    for letters_typed in &inputs {
        for index in 0..30usize {
            engine.pinyin_reset("s").expect("reset");
            let typed = type_keys(&engine, letters_typed);
            let Some(list) = typed.candidates.as_ref() else { break };
            if index >= list.texts.len() {
                break;
            }
            let said = list.consumed_lens.get(index).copied().unwrap_or(0) as usize;
            let said_letters = if said == 0 { 0 } else { letters(&typed.preedit[..said.min(typed.preedit.len())]) };
            let all = letters(&typed.preedit);
            let after = engine.pinyin_select("s", list.snapshot, index as u32, SelectKey::Digit as i32).expect("selection");
            let really = if after.candidates.is_none() && after.code == PinyinCode::Committed as i32 {
                all
            } else {
                all.saturating_sub(letters(&after.preedit))
            };
            total += 1;
            // Syllables the selection really consumed: whole syllables of the apostrophe-split pre-edit whose letters add up to `really`, else the letters as a fraction.
            let syllables: Vec<&str> = typed.preedit.split('\'').collect();
            let mut acc = 0;
            let really_syllables = syllables.iter().position(|s| {
                acc += s.len();
                acc == really
            });
            let chars = list.texts[index].chars().count();
            let kind = if list.texts[index].is_ascii() { "ascii" } else if list.texts[index].chars().all(|c| ('\u{3400}'..='\u{9fff}').contains(&c)) { "chinese" } else { "mixed" };
            let diff = |a: usize, b: usize| a as i64 - b as i64;
            match (said_letters, really == all) {
                (0, true) => whole_ok += 1,
                (0, false) => {
                    missed += 1;
                    let at = really_syllables.map_or("inside a syllable".to_string(), |j| format!("{:+}", diff(j + 1, chars)));
                    *shapes.entry(format!("said whole, was partial: {kind}, chars - syllables {:+}, consumed syllables - chars {at}", diff(chars, syllables.len()))).or_default() += 1;
                }
                (n, _) if n == really => right += 1,
                _ => {
                    wrong += 1;
                    let at = really_syllables.map_or("inside a syllable".to_string(), |j| format!("{:+}", diff(j + 1, chars)));
                    *shapes.entry(format!("said n, was not n: {kind}, consumed syllables - chars {at}, whole={}", really == all)).or_default() += 1;
                }
            }
        }
    }
    eprintln!("consumed_lens check on {schema}: {total} candidates of {} inputs: said whole and was whole {whole_ok}, said whole but was partial {missed}, said n and was n {right}, said n and was not n {wrong}", inputs.len());
    for (shape, count) in &shapes {
        eprintln!("  {count:5}  {shape}");
    }
    assert!(total > 0);
}
