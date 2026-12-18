//! Replay of the synthetic corpus (not run by default): feeds the results generated and recognized by `tools/vocab-corpus` into the Gateway's vocabulary correction, and measures hotword recall and false edits.
//!
//! The input is the directory described in `tools/vocab-corpus/README.md` (`corpus.jsonl`, `clips.jsonl`, `results-<engine>.jsonl`) plus the vocabulary directory:
//!
//! ```text
//! PINSHUO_VOCAB_DIR=tools/vocab-corpus/vocabulary PINSHUO_REPLAY_DIR=~/.local/share/pinshuo/vocab-corpus \
//!   cargo test -p pinshuo-gateway vocab_replay -- --ignored --nocapture
//! ```
//!
//! The text of each clip and each engine goes through four stages in turn:
//! - `raw`: the engine's text as-is;
//! - `exact`: decision 0008 exact replacement (`Gateway::correct_speech_exact`);
//! - `fuzzy`: exact replacement plus pronunciation-based fuzzy matching, single path with no peer comparison (the single-engine case);
//! - `peers`: each engine does exact replacement first, then fuzzy matching and consensus protection using **the texts of the other engines for the same clip** (the multi-engine case, decision 0036).
//!
//! A hit = every expected hotword of the sentence appears in the text in its **exact written form** (case-sensitive). `raw loose` ignores case, spaces and punctuation,
//! and measures how often "the engine actually heard it right, only the written form differed". A false edit = the text at this stage contains a vocabulary word that is not expected for this sentence and
//! is not in the engine's raw text either. Results are only printed to the terminal; the file given by `PINSHUO_REPLAY_OUT` has per-item details (including recognized text, written locally only).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde_json::{json, Value};

use crate::vocabulary::{Vocabulary, VocabularySource};

fn read_jsonl(path: &std::path::Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Case-insensitive, ignores spaces and punctuation: keeps only letters, digits and Chinese characters.
fn loose(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[derive(Default, Clone)]
struct Tally {
    pos: usize,
    raw: usize,
    raw_loose: usize,
    exact: usize,
    fuzzy: usize,
    peers: usize,
    /// Sentence count (positives plus negatives), the denominator for false edits.
    all: usize,
    spurious: [usize; 3],
}

fn contains_all(text: &str, expect: &[String]) -> bool {
    expect.iter().all(|term| text.contains(term.as_str()))
}

/// Vocabulary words that appear in a stage's text but are not expected and not in the raw text.
fn spurious(vocab: &Vocabulary, expect: &[String], raw: &str, stage: &str) -> Vec<String> {
    vocab
        .phrases()
        .into_iter()
        .filter(|term| {
            stage.contains(term.as_str()) && !raw.contains(term.as_str()) && !expect.contains(term)
        })
        .collect()
}

#[test]
#[ignore]
fn vocab_replay() {
    let (Ok(vocab_dir), Ok(replay_dir)) = (
        std::env::var("PINSHUO_VOCAB_DIR"),
        std::env::var("PINSHUO_REPLAY_DIR"),
    ) else {
        println!("PINSHUO_VOCAB_DIR / PINSHUO_REPLAY_DIR is not set");
        return;
    };
    let dir = PathBuf::from(replay_dir);
    let source = VocabularySource::new(Some(PathBuf::from(vocab_dir)));
    let (vocab, _) = source.current();
    let corpus: BTreeMap<String, Value> = read_jsonl(&dir.join("corpus.jsonl"))
        .into_iter()
        .map(|row| (row["id"].as_str().unwrap_or("").to_string(), row))
        .collect();
    let clips: BTreeMap<String, String> = read_jsonl(&dir.join("clips.jsonl"))
        .into_iter()
        .map(|c| {
            (
                c["clip"].as_str().unwrap_or("").to_string(),
                c["id"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    // engine -> (clip -> text)
    let mut engines: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(engine) = name
                .strip_prefix("results-")
                .and_then(|n| n.strip_suffix(".jsonl"))
            {
                let texts = read_jsonl(&entry.path())
                    .into_iter()
                    .map(|r| {
                        (
                            r["clip"].as_str().unwrap_or("").to_string(),
                            r["text"].as_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect();
                engines.insert(engine.to_string(), texts);
            }
        }
    }
    assert!(!engines.is_empty(), "no results-*.jsonl in the directory");

    // (engine, category) -> stats; category "ALL" is all of them.
    let mut tallies: BTreeMap<(String, String), Tally> = BTreeMap::new();
    let mut details: Vec<Value> = Vec::new();
    let mut any_hit: BTreeMap<String, (usize, usize)> = BTreeMap::new(); // category -> (positive count, hit by any engine)
    let clip_ids: Vec<&String> = clips.keys().collect();
    for clip in clip_ids {
        let Some(row) = clips.get(clip).and_then(|id| corpus.get(id)) else {
            continue;
        };
        let category = row["category"].as_str().unwrap_or("").to_string();
        let is_pos = row["kind"] == "pos";
        let expect: Vec<String> = row["expect"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let present: Vec<(&String, &String)> = engines
            .iter()
            .filter_map(|(name, texts)| texts.get(clip).map(|t| (name, t)))
            .collect();
        if present.is_empty() {
            continue;
        }
        let exact: Vec<String> = present
            .iter()
            .map(|(_, raw)| vocab.correct(raw, false).text)
            .collect();
        let mut any_peers = false;
        for (i, (engine, raw)) in present.iter().enumerate() {
            let fuzzy = vocab.correct(raw, true).text;
            let peers_texts: Vec<&str> = exact
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, t)| t.as_str())
                .collect();
            let peers = vocab.fuzzy_with_peers(&exact[i], &peers_texts).text;
            let stages = [&exact[i], &fuzzy, &peers];
            for cat in [category.as_str(), "ALL"] {
                let t = tallies
                    .entry((engine.to_string(), cat.to_string()))
                    .or_default();
                t.all += 1;
                for (k, stage) in stages.iter().enumerate() {
                    if !spurious(&vocab, &expect, raw, stage).is_empty() {
                        t.spurious[k] += 1;
                    }
                }
                if is_pos {
                    t.pos += 1;
                    t.raw += contains_all(raw, &expect) as usize;
                    t.raw_loose += expect.iter().all(|e| loose(raw).contains(&loose(e))) as usize;
                    t.exact += contains_all(&exact[i], &expect) as usize;
                    t.fuzzy += contains_all(&fuzzy, &expect) as usize;
                    t.peers += contains_all(&peers, &expect) as usize;
                }
            }
            if is_pos && contains_all(&peers, &expect) {
                any_peers = true;
            }
            details.push(json!({
                "clip": clip, "engine": engine, "category": category, "expect": expect,
                "raw": raw, "exact": exact[i], "fuzzy": fuzzy, "peers": peers,
            }));
        }
        if is_pos {
            for cat in [category.as_str(), "ALL"] {
                let e = any_hit.entry(cat.to_string()).or_default();
                e.0 += 1;
                e.1 += any_peers as usize;
            }
        }
    }

    let pct = |a: usize, b: usize| {
        if b == 0 {
            "  - ".to_string()
        } else {
            format!("{:>3.0}%", a as f64 * 100.0 / b as f64)
        }
    };
    println!("\nengine      category                  positive | raw  loose  exact  fuzzy  peers | false-edit sentences (exact/fuzzy/peers) / total sentences");
    for ((engine, cat), t) in &tallies {
        println!(
            "{engine:<11} {cat:<24} {:>5} | {}  {}  {}  {}  {}       | {}/{}/{} / {}",
            t.pos,
            pct(t.raw, t.pos),
            pct(t.raw_loose, t.pos),
            pct(t.exact, t.pos),
            pct(t.fuzzy, t.pos),
            pct(t.peers, t.pos),
            t.spurious[0],
            t.spurious[1],
            t.spurious[2],
            t.all
        );
    }
    println!("\nmulti-engine (any engine hits after peer comparison):");
    for (cat, (n, hit)) in &any_hit {
        println!("  {cat:<24} {:>5} items,{}", n, pct(*hit, *n));
    }
    if let Ok(out) = std::env::var("PINSHUO_REPLAY_OUT") {
        let text: String = details.iter().map(|d| format!("{d}\n")).collect();
        fs::write(&out, text).expect("failed to write details");
        println!("\ndetails (including recognized text) written to {out}");
    }
}
