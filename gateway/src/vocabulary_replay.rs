//! 合成语料的重放(默认不跑):把 `tools/vocab-corpus` 生成、识别出来的结果,交给 Gateway 的词表修正,统计热词的召回和误改。
//!
//! 输入是 `tools/vocab-corpus/README.md` 里描述的目录(`corpus.jsonl`、`clips.jsonl`、`results-<引擎>.jsonl`)和词表目录:
//!
//! ```text
//! PINSHUO_VOCAB_DIR=tools/vocab-corpus/vocabulary PINSHUO_REPLAY_DIR=~/.local/share/pinshuo/vocab-corpus \
//!   cargo test -p pinshuo-gateway vocab_replay -- --ignored --nocapture
//! ```
//!
//! 每个音频、每个引擎的文字依次经过四个阶段:
//! - `raw`:引擎原样的文字;
//! - `exact`:决策 0008 的精确替换(`Gateway::correct_speech_exact`);
//! - `fuzzy`:精确替换加读音模糊匹配,单路、没有对照(单引擎的情况);
//! - `peers`:每个引擎先做精确替换,再带着**同一个音频其他引擎的文字**做模糊匹配和共识保护(多引擎的情况,决策 0036)。
//!
//! 命中 = 句子里每个预期的热词都按**原样写法**出现在文字里(区分大小写)。`raw 宽松` 不区分大小写、忽略空格和标点,
//! 用来看"引擎其实听对了、只是写法不同"的比例。误改 = 这个阶段的文字里多出了一个词表里的词,而它不是这句话预期的、
//! 引擎原文里也没有。结果只在终端打印;`PINSHUO_REPLAY_OUT` 指定的文件里有逐条明细(含识别文字,只写本机)。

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

/// 不区分大小写、忽略空格和标点:只留字母数字和汉字。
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
    /// 句子数(正例加反例),误改的分母。
    all: usize,
    spurious: [usize; 3],
}

fn contains_all(text: &str, expect: &[String]) -> bool {
    expect.iter().all(|term| text.contains(term.as_str()))
}

/// 阶段文字里多出来的词表词(不是预期的、原文里也没有)。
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
        println!("没设 PINSHUO_VOCAB_DIR / PINSHUO_REPLAY_DIR");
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
    // 引擎 → (音频 → 文字)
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
    assert!(!engines.is_empty(), "目录里没有 results-*.jsonl");

    // (引擎, 类别) → 统计;类别 "ALL" 是全部。
    let mut tallies: BTreeMap<(String, String), Tally> = BTreeMap::new();
    let mut details: Vec<Value> = Vec::new();
    let mut any_hit: BTreeMap<String, (usize, usize)> = BTreeMap::new(); // 类别 → (正例数, 任一引擎命中)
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
    println!("\n引擎        类别                      正例 | 原样  宽松  精确  模糊  多引擎对照 | 误改句数(精确/模糊/对照)/总句数");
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
    println!("\n多引擎(任一引擎在对照之后命中):");
    for (cat, (n, hit)) in &any_hit {
        println!("  {cat:<24} {:>5} 条,{}", n, pct(*hit, *n));
    }
    if let Ok(out) = std::env::var("PINSHUO_REPLAY_OUT") {
        let text: String = details.iter().map(|d| format!("{d}\n")).collect();
        fs::write(&out, text).expect("写明细失败");
        println!("\n明细(含识别文字)写到 {out}");
    }
}
