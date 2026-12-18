//! Vocabulary: hotwords and speech terms (decision 0008, corresponding to the Taijie input method's `speech-correction.h`).
//!
//! Two kinds of file, in two subdirectories of the vocabulary directory; every `*.txt` in each subdirectory is read (sorted by file name):
//! - `voice-terms/`: each line is `correct spelling | misrecognized spelling [| another misrecognized spelling]`. A `#` at the start is a comment. Misrecognized spellings are replaced locally with the correct spelling,
//!   and the correct spelling is also a word to bias recognition toward.
//! - `hotwords/`: each line is `word [pinyin]`, and a `#` starts a comment after it. The word is one to bias recognition toward; the pinyin is only for typing teaching and is not read here.
//!
//! Replacement only happens locally in the Gateway; nothing is submitted to any engine, and the vocabulary files are not changed. The original text is kept by the caller, so it can be reversed.
//! When one misrecognized spelling maps to different correct spellings on two lines, it is ambiguous and the whole entry is dropped, not replaced. ASCII letters are case-insensitive; the edges of an ASCII word
//! must not fall inside a longer ASCII word (misrecognized spelling `HG Code` does not match `XHG Codex`).
//!
//! Files read from the vocabulary directory are re-read only when their modification time or size changes, so editing the vocabulary takes effect on the next voice segment without a restart. Files that cannot be read
//! are skipped; a missing directory means an empty vocabulary; vocabulary problems never make recognition fail.
//!
//! Recognized text and vocabulary contents are only processed in memory and are not logged; logs record only counts.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::vocabulary_fuzzy::Fuzzy;

/// Shortest interval between checks of whether files in the same vocabulary directory changed. Every voice segment and every backend health check asks, so there is no need to stat each time.
const RECHECK: Duration = Duration::from_millis(500);
/// Upper limit on the number of words sent to an engine. A backend's own limit may be smaller; it takes from the front.
pub(crate) const MAX_PHRASES: usize = 1000;

/// Folding for comparison: only ASCII uppercase letters are lowercased; other characters are untouched (consistent with Taijie, does not touch Chinese characters).
fn fold(c: char) -> char {
    c.to_ascii_lowercase()
}

fn ascii_alnum(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

fn folded(text: &str) -> String {
    text.chars().map(fold).collect()
}

/// Result of a replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Applied {
    pub text: String,
    /// Number of places rewritten (a difference only in case also counts as one place).
    pub replaced: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    correct: String,
    wrong: Vec<char>,
}

/// Speech glossary: replacement rules plus correct spellings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Glossary {
    /// Longer misrecognized spellings first: at the same position, the most specific one matches first.
    rules: Vec<Rule>,
    /// Correct spellings (deduplicated, longer first), for matching.
    targets: Vec<Vec<char>>,
    /// Correct spellings (deduplicated), in the order they appear in the file, for sending to the engine.
    ordered: Vec<String>,
}

impl Glossary {
    /// Parses the text of `voice-terms`. Lines in the wrong format are skipped.
    pub(crate) fn parse(text: &str) -> Self {
        let mut pairs: Vec<(String, String)> = Vec::new();
        let mut targets_of: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = line.split('|').map(str::trim).collect();
            if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
                continue;
            }
            for wrong in &parts[1..] {
                if *wrong == parts[0] {
                    continue;
                }
                pairs.push((parts[0].to_string(), (*wrong).to_string()));
                targets_of
                    .entry(folded(wrong))
                    .or_default()
                    .insert(parts[0].to_string());
            }
        }
        let mut glossary = Glossary::default();
        let mut seen_targets: BTreeSet<String> = BTreeSet::new();
        let mut seen_wrong: BTreeSet<String> = BTreeSet::new();
        let mut targets: Vec<String> = Vec::new();
        for (correct, wrong) in &pairs {
            if seen_targets.insert(correct.clone()) {
                targets.push(correct.clone());
            }
            let key = folded(wrong);
            if targets_of.get(&key).is_some_and(|set| set.len() > 1) {
                continue; // ambiguous
            }
            if !seen_wrong.insert(key) {
                continue;
            }
            glossary.rules.push(Rule {
                correct: correct.clone(),
                wrong: wrong.chars().collect(),
            });
        }
        // Stable sort: same length keeps the order from the file.
        glossary
            .rules
            .sort_by(|a, b| b.wrong.len().cmp(&a.wrong.len()));
        glossary.ordered = targets.clone();
        targets.sort_by_key(|t| std::cmp::Reverse(t.chars().count()));
        glossary.targets = targets.iter().map(|t| t.chars().collect()).collect();
        glossary
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.targets.is_empty()
    }

    /// Rewrites all known misrecognized spellings. Correct spellings already in the text are kept (using the spelling from the vocabulary), even if a misrecognized spelling is part of them:
    /// the misrecognized spelling `Hagi` does not turn `HagiCode` into `HagiCodeCode`.
    pub(crate) fn apply(&self, text: &str) -> Applied {
        if self.is_empty() {
            return Applied {
                text: text.to_string(),
                replaced: 0,
            };
        }
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut replaced = 0;
        let mut i = 0;
        while i < chars.len() {
            let rule = self
                .rules
                .iter()
                .find(|rule| matches_at(&chars, i, &rule.wrong));
            let target = self.targets.iter().find(|t| matches_at(&chars, i, t));
            let wrong_len = rule.map_or(0, |rule| rule.wrong.len());
            match (target, rule) {
                (Some(target), _) if target.len() >= wrong_len => {
                    if chars[i..i + target.len()] != target[..] {
                        replaced += 1; // only the case differs
                    }
                    out.extend(target.iter());
                    i += target.len();
                }
                (_, Some(rule)) => {
                    out.push_str(&rule.correct);
                    replaced += 1;
                    i += rule.wrong.len();
                }
                _ => {
                    out.push(chars[i]);
                    i += 1;
                }
            }
        }
        Applied {
            text: out,
            replaced,
        }
    }

    /// How many different correct spellings appear in the text.
    pub(crate) fn count_targets(&self, text: &str) -> usize {
        let chars: Vec<char> = text.chars().collect();
        self.targets
            .iter()
            .filter(|target| (0..chars.len()).any(|i| matches_at(&chars, i, target)))
            .count()
    }
}

/// Whether `pat` appears in `text[i..]` (ASCII letters are case-insensitive). The edges of an ASCII word must not fall inside a longer ASCII word.
fn matches_at(text: &[char], i: usize, pat: &[char]) -> bool {
    if pat.is_empty() || i + pat.len() > text.len() {
        return false;
    }
    if text[i..i + pat.len()]
        .iter()
        .zip(pat)
        .any(|(a, b)| fold(*a) != fold(*b))
    {
        return false;
    }
    if ascii_alnum(pat[0]) && i > 0 && ascii_alnum(text[i - 1]) {
        return false;
    }
    let end = i + pat.len();
    if ascii_alnum(pat[pat.len() - 1]) && end < text.len() && ascii_alnum(text[end]) {
        return false;
    }
    true
}

/// Hotword table plus glossary: all content from one read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Vocabulary {
    glossary: Glossary,
    /// Hotwords, in the order they appear in the file, deduplicated.
    hotwords: Vec<String>,
    /// Pronunciation fuzzy matching (decision 0036), built from terms and hotwords.
    fuzzy: Fuzzy,
}

/// Engine scoring bonus: when the engine itself got a term right, it scores higher than one the vocabulary corrected.
const NATIVE_TERM_BONUS: u32 = 300;
const FIXED_TERM_BONUS: u32 = 100;
/// A fuzzy-matched correction is less certain than an exact-replacement correction, so its bonus is lower.
const FUZZY_TERM_BONUS: u32 = 60;

/// What one recognition path looks like after the vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Corrected {
    pub text: String,
    pub replaced: usize,
    /// Score for sorting: number of terms in the text times the bonus. Terms the engine got right score high; terms corrected by the vocabulary score low.
    pub score: u32,
}

impl Vocabulary {
    pub(crate) fn from_texts(voice_terms: &str, hotwords: &str) -> Self {
        let mut seen = BTreeSet::new();
        let mut words = Vec::new();
        for raw in hotwords.lines() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if let Some(word) = line.split_whitespace().next() {
                if seen.insert(word.to_string()) {
                    words.push(word.to_string());
                }
            }
        }
        let mut vocabulary = Self {
            glossary: Glossary::parse(voice_terms),
            hotwords: words,
            fuzzy: Fuzzy::default(),
        };
        vocabulary.fuzzy = Fuzzy::build(&vocabulary.phrases());
        vocabulary
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.glossary.is_empty() && self.hotwords.is_empty()
    }

    /// Performs replacement on one recognition path and computes its score. Returns it unchanged when the vocabulary has no usable rules.
    /// When `fuzzy` is true, after exact replacement, fragments that sound like hotwords are changed into hotwords by pronunciation (decision 0036).
    pub(crate) fn correct(&self, raw: &str, fuzzy: bool) -> Corrected {
        let native = self.glossary.count_targets(raw);
        let applied = self.glossary.apply(raw);
        let total = self.glossary.count_targets(&applied.text);
        let mut score = native as u32 * NATIVE_TERM_BONUS
            + total.saturating_sub(native) as u32 * FIXED_TERM_BONUS;
        let (text, fuzzy_fixed) = if fuzzy {
            self.fuzzy.apply(&applied.text)
        } else {
            (applied.text, 0)
        };
        score += fuzzy_fixed as u32 * FUZZY_TERM_BONUS;
        Corrected {
            text,
            replaced: applied.replaced + fuzzy_fixed,
            score,
        }
    }

    /// Only does pronunciation fuzzy matching (no exact replacement); `peers` is the text of the other channels for the same segment, used for consensus protection (decision 0036).
    /// Returns the rewritten text, the count and the increment of the sort score. Multi-engine calls it only after every path has its final result, so it is separate from [`Vocabulary::correct`].
    pub(crate) fn fuzzy_with_peers(&self, text: &str, peers: &[&str]) -> Corrected {
        let (text, fixed) = self.fuzzy.apply_with_peers(text, peers);
        Corrected {
            text,
            replaced: fixed,
            score: fixed as u32 * FUZZY_TERM_BONUS,
        }
    }

    /// Words sent to the engine: the correct spellings of terms first, then hotwords; deduplicated; at most [`MAX_PHRASES`] entries.
    pub(crate) fn phrases(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for phrase in self
            .glossary
            .ordered
            .iter()
            .chain(self.hotwords.iter())
            .cloned()
        {
            if seen.insert(phrase.clone()) {
                out.push(phrase);
                if out.len() >= MAX_PHRASES {
                    break;
                }
            }
        }
        out
    }
}

/// Vocabulary source: a directory, re-read when files change.
///
/// `directory` being `None` means the vocabulary is off (config `"off"`): always an empty vocabulary.
#[derive(Debug)]
pub(crate) struct VocabularySource {
    directory: Option<PathBuf>,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    vocabulary: Arc<Vocabulary>,
    /// File signature corresponding to the current content; `None` means not read yet.
    signature: Option<Vec<(PathBuf, SystemTime, u64)>>,
    checked: Option<Instant>,
    /// Incremented by one each time the content changes; used when sending to the engine to decide whether to send again.
    generation: u64,
}

impl VocabularySource {
    /// `setting` is `vocabulary_dir` from the config: `None` uses the default location, `"off"` turns it off, anything else is a directory.
    pub(crate) fn from_setting(setting: Option<&str>) -> Self {
        let directory = match setting {
            Some("off") => None,
            Some(path) => Some(PathBuf::from(path)),
            None => default_directory(),
        };
        Self::new(directory)
    }

    pub(crate) fn new(directory: Option<PathBuf>) -> Self {
        Self {
            directory,
            state: Mutex::new(State {
                vocabulary: Arc::new(Vocabulary::default()),
                signature: None,
                checked: None,
                generation: 0,
            }),
        }
    }

    /// The current vocabulary and its generation number. Re-read when files change; the number is only incremented when the content really changes.
    pub(crate) fn current(&self) -> (Arc<Vocabulary>, u64) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(directory) = self.directory.as_deref() else {
            return (state.vocabulary.clone(), state.generation);
        };
        if state
            .checked
            .is_some_and(|checked| checked.elapsed() < RECHECK)
        {
            return (state.vocabulary.clone(), state.generation);
        }
        state.checked = Some(Instant::now());
        let files = list_files(directory);
        let signature = signature_of(&files);
        if state.signature.as_ref() == Some(&signature) {
            return (state.vocabulary.clone(), state.generation);
        }
        let voice_terms = read_all(&files, "voice-terms");
        let hotwords = read_all(&files, "hotwords");
        let vocabulary = Vocabulary::from_texts(&voice_terms, &hotwords);
        let changed = *state.vocabulary != vocabulary;
        state.signature = Some(signature);
        if changed {
            state.vocabulary = Arc::new(vocabulary);
            state.generation += 1;
        }
        (state.vocabulary.clone(), state.generation)
    }
}

/// Default location: `$XDG_DATA_HOME/pinshuo/vocabulary` (or `$HOME/.local/share/pinshuo/vocabulary` if unset);
/// if it does not exist but the Taijie input method's vocabulary directory `…/taijie-ime/vocabulary` exists, reads Taijie's (the two input methods share the vocabulary).
fn default_directory() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".local/share"))
        })?;
    let own = base.join("pinshuo/vocabulary");
    let taijie = base.join("taijie-ime/vocabulary");
    if !own.is_dir() && taijie.is_dir() {
        Some(taijie)
    } else {
        Some(own)
    }
}

/// (category, file path), sorted by category and file name.
fn list_files(directory: &Path) -> Vec<(&'static str, PathBuf)> {
    let mut files = Vec::new();
    for kind in ["voice-terms", "hotwords"] {
        let Ok(entries) = fs::read_dir(directory.join(kind)) else {
            continue;
        };
        let mut names: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "txt") && path.is_file())
            .collect();
        names.sort();
        files.extend(names.into_iter().map(|path| (kind, path)));
    }
    files
}

fn signature_of(files: &[(&'static str, PathBuf)]) -> Vec<(PathBuf, SystemTime, u64)> {
    files
        .iter()
        .map(|(_, path)| {
            let meta = fs::metadata(path).ok();
            (
                path.clone(),
                meta.as_ref()
                    .and_then(|m| m.modified().ok())
                    .unwrap_or(SystemTime::UNIX_EPOCH),
                meta.map_or(0, |m| m.len()),
            )
        })
        .collect()
}

fn read_all(files: &[(&'static str, PathBuf)], kind: &str) -> String {
    let mut all = String::new();
    for (k, path) in files {
        if *k != kind {
            continue;
        }
        if let Ok(text) = fs::read_to_string(path) {
            all.push_str(&text);
            all.push('\n');
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glossary(text: &str) -> Glossary {
        Glossary::parse(text)
    }

    #[test]
    fn replaces_misrecognitions_and_counts_them() {
        let g = glossary("HagiCode | Hegic Code | 哈吉扣的\n");
        let r = g.apply("我在用 Hegic Code 写代码,哈吉扣的很好用");
        assert_eq!(r.text, "我在用 HagiCode 写代码,HagiCode很好用");
        assert_eq!(r.replaced, 2);
    }

    #[test]
    fn ascii_matching_ignores_case_but_respects_word_edges() {
        let g = glossary("HagiCode | HG Code\n");
        assert_eq!(g.apply("hg code").text, "HagiCode");
        assert_eq!(g.apply("XHG Codex").text, "XHG Codex", "does not replace inside a longer ASCII word");
        assert_eq!(g.apply("用HG Code吧").text, "用HagiCode吧", "a Chinese character next to it counts as an edge");
    }

    #[test]
    fn a_correct_term_inside_the_text_survives_a_shorter_wrong_form() {
        let g = glossary("HagiCode | Hagi\n");
        let r = g.apply("HagiCode 和 Hagi");
        assert_eq!(r.text, "HagiCode 和 HagiCode");
        assert_eq!(r.replaced, 1, "an already-correct HagiCode does not count as rewritten");
    }

    #[test]
    fn case_only_difference_counts_as_a_replacement() {
        let g = glossary("HagiCode | Hegic Code\n");
        let r = g.apply("hagicode");
        assert_eq!(r.text, "HagiCode");
        assert_eq!(r.replaced, 1);
    }

    #[test]
    fn ambiguous_wrong_forms_are_dropped() {
        let g = glossary("Alpha | al fa\nBeta | AL FA\n");
        assert_eq!(g.apply("al fa").text, "al fa");
        assert_eq!(g.rules.len(), 0);
    }

    #[test]
    fn longer_wrong_form_wins_at_a_position() {
        let g = glossary("甲 | 阿\n乙丙 | 阿比\n");
        assert_eq!(g.apply("阿比来了").text, "乙丙来了");
    }

    #[test]
    fn malformed_lines_comments_and_blank_lines_are_skipped() {
        let g = glossary("# 注释\n\n只有一段\nA | \n | B\nGood | bad\n");
        assert_eq!(g.rules.len(), 1);
        assert_eq!(g.apply("bad").text, "Good");
    }

    #[test]
    fn empty_glossary_changes_nothing() {
        let r = Glossary::default().apply("原样 Text");
        assert_eq!(r.text, "原样 Text");
        assert_eq!(r.replaced, 0);
    }

    #[test]
    fn hotwords_take_the_first_word_and_drop_pinyin_and_comments() {
        let v = Vocabulary::from_texts("", "# 头\n热词 reci\n热词 reci2\nHagiCode  # 尾注\n");
        assert_eq!(v.phrases(), vec!["热词", "HagiCode"]);
    }

    #[test]
    fn phrases_put_terms_first_and_dedupe() {
        let v = Vocabulary::from_texts("HagiCode | Hegic Code\nDSPy | DS Py\n", "DSPy dspy\n新词 xinci\n");
        assert_eq!(v.phrases(), vec!["HagiCode", "DSPy", "新词"]);
    }

    #[test]
    fn native_terms_outscore_fixed_ones() {
        let v = Vocabulary::from_texts("HagiCode | Hegic Code\n", "");
        let native = v.correct("用 HagiCode 吧", false);
        let fixed = v.correct("用 Hegic Code 吧", false);
        assert_eq!(native.text, fixed.text);
        assert!(native.score > fixed.score && fixed.score > 0);
        assert_eq!(v.correct("没有术语", false).score, 0);
    }

    #[test]
    fn source_reads_both_kinds_and_reloads_only_when_content_changes() {
        let dir = tempdir("reload");
        fs::create_dir_all(dir.join("voice-terms")).unwrap();
        fs::create_dir_all(dir.join("hotwords")).unwrap();
        fs::write(dir.join("voice-terms/a.txt"), "HagiCode | Hegic Code\n").unwrap();
        fs::write(dir.join("hotwords/b.txt"), "热词 reci\n").unwrap();
        let source = VocabularySource::new(Some(dir.clone()));
        let (v1, g1) = source.current();
        assert_eq!(v1.phrases(), vec!["HagiCode", "热词"]);
        assert_eq!(g1, 1);
        // No change: the number stays the same.
        let (_, g2) = source.current();
        assert_eq!(g2, g1);
        // Content changed: read on the next check (after RECHECK).
        std::thread::sleep(RECHECK + Duration::from_millis(50));
        fs::write(dir.join("hotwords/b.txt"), "热词 reci\n新词 xinci\n").unwrap();
        let (v3, g3) = source.current();
        assert_eq!(v3.phrases(), vec!["HagiCode", "热词", "新词"]);
        assert_eq!(g3, g1 + 1);
        fs::remove_dir_all(dir).ok();
    }

    /// Vocabulary written by the command line (`pinshuo-config`), readable by the Gateway.
    #[test]
    fn files_written_by_the_cli_library_are_read_as_written() {
        use pinshuo_config::vocabulary::Vocabulary as Written;
        let dir = tempdir("cli-written");
        let written = Written::new(&dir);
        written.add_voice_hotword("拼说").unwrap();
        written
            .add_term("HagiCode", &["哈基扣".to_string(), "Hegic Code".to_string()])
            .unwrap();
        let source = VocabularySource::new(Some(dir.clone()));
        let (v, _) = source.current();
        assert_eq!(v.phrases(), vec!["HagiCode", "拼说"]);
        assert_eq!(v.correct("哈基扣 hegic code", false).text, "HagiCode HagiCode");
        // Also unreadable after deleting it.
        std::thread::sleep(RECHECK + Duration::from_millis(50));
        written.remove_voice_hotword("拼说").unwrap();
        written.remove_term("HagiCode", None).unwrap();
        assert!(source.current().0.is_empty());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn missing_directory_and_off_are_empty() {
        let source = VocabularySource::new(Some(PathBuf::from("/nonexistent/pinshuo-vocab")));
        assert!(source.current().0.is_empty());
        let off = VocabularySource::from_setting(Some("off"));
        assert!(off.current().0.is_empty());
        assert_eq!(off.current().1, 0);
    }

    fn tempdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pinshuo-vocab-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }
}
