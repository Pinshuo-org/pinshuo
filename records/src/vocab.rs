//! All-time vocabulary counts: covers every undeleted `events-*.jsonl` in the data directory, independent of time.
//!
//! Definitions:
//! - Decisions undone by Backspace (`undone`) are not counted; speech re-choices (`rechosen`) are counted by the new text.
//! - Pinyin (`pinyin`): Chinese and mixed Chinese-English words are kept as written (single characters skipped); pure English is split into words and lowercased.
//! - Speech (`speech`): Chinese is segmented with `jieba-rs` (single characters skipped); English is split at non-alphanumeric boundaries and lowercased.

use std::collections::HashMap;
use std::sync::OnceLock;

use jieba_rs::Jieba;
use serde::Serialize;

use crate::dataset::Dataset;
use crate::model::Kind;

static JIEBA: OnceLock<Jieba> = OnceLock::new();

fn jieba() -> &'static Jieba {
    JIEBA.get_or_init(Jieba::new)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VocabLang {
    Zh,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LangFilter {
    All,
    Zh,
    En,
}

impl LangFilter {
    pub fn parse(raw: Option<&str>) -> Option<Self> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None | Some("all") => Some(Self::All),
            Some("zh") => Some(Self::Zh),
            Some("en") => Some(Self::En),
            Some(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VocabEntry {
    pub word: String,
    pub count: u64,
    pub pinyin: u64,
    pub speech: u64,
    pub lang: VocabLang,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VocabPage {
    pub total_words: usize,
    pub total_occurrences: u64,
    pub matched_words: usize,
    pub matched_occurrences: u64,
    pub offset: usize,
    pub limit: usize,
    pub items: Vec<VocabEntry>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct VocabIndex {
    pub items: Vec<VocabEntry>,
    pub total_occurrences: u64,
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2CEAF
            | 0x2CEB0..=0x323AF
    )
}

fn trim_token(s: &str) -> &str {
    s.trim_matches(|c: char| !c.is_alphanumeric() && !is_cjk(c))
}

fn tokenize_english(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| part.len() >= 2 && part.chars().any(|c| c.is_ascii_alphabetic()))
        .map(str::to_ascii_lowercase)
        .collect()
}

fn extract_pinyin_tokens(text: &str) -> Vec<String> {
    let clean = trim_token(text.trim());
    if clean.is_empty() {
        return Vec::new();
    }
    if clean.chars().any(is_cjk) {
        if clean.chars().count() < 2 {
            return Vec::new();
        }
        return vec![clean.to_string()];
    }
    tokenize_english(clean)
}

fn extract_speech_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for seg in jieba().cut(text, true) {
        if seg.chars().any(is_cjk) {
            let clean = trim_token(seg);
            if clean.chars().count() >= 2 {
                out.push(clean.to_string());
            }
        } else {
            out.extend(tokenize_english(seg));
        }
    }
    out
}

#[derive(Default)]
struct CountsAcc {
    pinyin: u64,
    speech: u64,
    lang: Option<VocabLang>,
}

impl VocabIndex {
    pub fn build(dataset: &Dataset) -> Self {
        let mut map: HashMap<String, CountsAcc> = HashMap::new();
        for decision in &dataset.decisions {
            if decision.undone || decision.text.is_empty() {
                continue;
            }
            match decision.kind {
                Kind::Pinyin { .. } => {
                    for word in extract_pinyin_tokens(&decision.text) {
                        let lang = if word.chars().any(is_cjk) {
                            VocabLang::Zh
                        } else {
                            VocabLang::En
                        };
                        let entry = map.entry(word).or_default();
                        entry.pinyin += 1;
                        entry.lang.get_or_insert(lang);
                    }
                }
                Kind::Speech { .. } => {
                    for word in extract_speech_tokens(&decision.text) {
                        let lang = if word.chars().any(is_cjk) {
                            VocabLang::Zh
                        } else {
                            VocabLang::En
                        };
                        let entry = map.entry(word).or_default();
                        entry.speech += 1;
                        entry.lang.get_or_insert(lang);
                    }
                }
            }
        }

        let mut total_occurrences = 0u64;
        let mut items: Vec<VocabEntry> = map
            .into_iter()
            .map(|(word, acc)| {
                let count = acc.pinyin + acc.speech;
                total_occurrences += count;
                VocabEntry {
                    word,
                    count,
                    pinyin: acc.pinyin,
                    speech: acc.speech,
                    lang: acc.lang.unwrap_or(VocabLang::Zh),
                }
            })
            .collect();

        items.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.word.cmp(&b.word)));
        Self {
            items,
            total_occurrences,
        }
    }

    pub fn query(&self, q: &str, lang: LangFilter, limit: usize, offset: usize) -> VocabPage {
        let needle = q.trim().to_lowercase();
        let mut matched_words = 0usize;
        let mut matched_occurrences = 0u64;
        let mut page_items = Vec::new();

        for item in &self.items {
            let lang_ok = match lang {
                LangFilter::All => true,
                LangFilter::Zh => item.lang == VocabLang::Zh,
                LangFilter::En => item.lang == VocabLang::En,
            };
            if !lang_ok {
                continue;
            }
            if !needle.is_empty() && !item.word.to_lowercase().contains(&needle) {
                continue;
            }
            if matched_words >= offset && page_items.len() < limit {
                page_items.push(item.clone());
            }
            matched_words += 1;
            matched_occurrences += item.count;
        }

        VocabPage {
            total_words: self.items.len(),
            total_occurrences: self.total_occurrences,
            matched_words,
            matched_occurrences,
            offset,
            limit,
            items: page_items,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Decision, Selection};

    fn pinyin_decision(seq: u64, text: &str, undone: bool) -> Decision {
        Decision {
            boot_id: "b".into(),
            seq,
            time_ms: seq * 1000,
            chars: text.chars().count() as u32,
            text: text.into(),
            kind: Kind::Pinyin {
                letters: 4,
                rank: 0,
                from_personal_lexicon: false,
                sources: vec![],
                backends_total: 0,
                from_segments: false,
            },
            undone,
            rechosen: false,
        }
    }

    fn speech_decision(seq: u64, text: &str, undone: bool) -> Decision {
        Decision {
            boot_id: "b".into(),
            seq,
            time_ms: seq * 1000,
            chars: text.chars().count() as u32,
            text: text.into(),
            kind: Kind::Speech {
                selection: Selection::AutoAgreed,
                engines: vec!["azure".into()],
                offers: Vec::new(),
                deliberation_ms: 0,
                lanes: vec![],
                timing: Default::default(),
            },
            undone,
            rechosen: false,
        }
    }

    #[test]
    fn builds_bilingual_vocab_skipping_single_chars_and_undone() {
        let dataset = Dataset {
            decisions: vec![
                pinyin_decision(1, "拼说", false),
                pinyin_decision(2, "的", false),      // single character, skipped
                pinyin_decision(3, "Hello", false),   // English, lowercased
                pinyin_decision(4, "撤销词", true),   // undone, skipped
                speech_decision(5, "今天天气不错，Hello Rust!", false),
                speech_decision(6, "拼说真好用", false),
            ],
            ..Dataset::default()
        };

        let index = VocabIndex::build(&dataset);
        let find = |w: &str| index.items.iter().find(|e| e.word == w);

        assert!(find("的").is_none(), "single characters are not counted");
        assert!(find("撤销词").is_none(), "undone decisions are not counted");

        let hello = find("hello").unwrap();
        assert_eq!((hello.count, hello.pinyin, hello.speech, hello.lang), (2, 1, 1, VocabLang::En));

        let rust = find("rust").unwrap();
        assert_eq!((rust.count, rust.pinyin, rust.speech, rust.lang), (1, 0, 1, VocabLang::En));

        let pinshuo = find("拼说").unwrap();
        assert_eq!(pinshuo.pinyin, 1);
        assert_eq!(pinshuo.lang, VocabLang::Zh);

        assert!(find("不错").is_some());
    }

    #[test]
    fn query_supports_search_lang_filter_and_pagination() {
        let dataset = Dataset {
            decisions: vec![
                pinyin_decision(1, "拼说", false),
                pinyin_decision(2, "拼说", false),
                pinyin_decision(3, "输入法", false),
                pinyin_decision(4, "Rust", false),
            ],
            ..Dataset::default()
        };
        let index = VocabIndex::build(&dataset);

        let page1 = index.query("", LangFilter::All, 2, 0);
        assert_eq!(page1.total_words, 3);
        assert_eq!(page1.matched_words, 3);
        assert_eq!(page1.items.len(), 2);
        assert_eq!(page1.items[0].word, "拼说");
        assert_eq!(page1.items[0].count, 2);

        let page2 = index.query("", LangFilter::All, 2, 2);
        assert_eq!(page2.items.len(), 1);

        let en = index.query("", LangFilter::En, 10, 0);
        assert_eq!(en.matched_words, 1);
        assert_eq!(en.items[0].word, "rust");

        let search = index.query("ru", LangFilter::All, 10, 0);
        assert_eq!(search.matched_words, 1);
        assert_eq!(search.items[0].word, "rust");
    }
}
