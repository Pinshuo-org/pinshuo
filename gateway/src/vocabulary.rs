//! 词表:热词和语音术语(决策 0008,对应台阶输入法的 `speech-correction.h`)。
//!
//! 两类文件,放在词表目录下的两个子目录里,每个子目录读全部 `*.txt`(按文件名排序):
//! - `voice-terms/`:每行 `正确写法 | 误识别写法 [| 另一种误识别]`。`#` 开头是注释。误识别写法在本地被替换成正确写法,
//!   正确写法也是识别时要偏向的词。
//! - `hotwords/`:每行 `词 [拼音]`,`#` 之后是注释。词是识别时要偏向的词;拼音只给打字教词用,这里不读。
//!
//! 替换只发生在 Gateway 本地,不向任何引擎提交,也不改词表文件。原文由调用方保留,所以可以逆转。
//! 一种误识别写法被两行映射到不同的正确写法时有歧义,整条丢弃,不替换。ASCII 字母不分大小写;ASCII 单词的边缘
//! 不能落在更长的 ASCII 单词里面(误识别写法 `HG Code` 不会命中 `XHG Codex`)。
//!
//! 词表目录会被读到的文件只在修改时间或大小变化时重新读,所以改了词表下一段语音就生效,不用重启。读不了的文件
//! 跳过,目录不存在就是空词表;词表问题不会让识别失败。
//!
//! 识别文字和词表内容只在内存里处理,不写日志;日志只记数量。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::vocabulary_fuzzy::Fuzzy;

/// 同一个词表目录,检查文件是否变化的最短间隔。语音每一段、每个后端的健康检查都会问,不必每次都 stat。
const RECHECK: Duration = Duration::from_millis(500);
/// 下发给引擎的词数上限。后端自己的上限可能更小,它从前面取。
pub(crate) const MAX_PHRASES: usize = 1000;

/// 比较用的折叠:只把 ASCII 大写字母转小写,别的字符不动(与台阶一致,不碰汉字)。
fn fold(c: char) -> char {
    c.to_ascii_lowercase()
}

fn ascii_alnum(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

fn folded(text: &str) -> String {
    text.chars().map(fold).collect()
}

/// 替换的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Applied {
    pub text: String,
    /// 被改写的处数(只是大小写不同也算一处)。
    pub replaced: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    correct: String,
    wrong: Vec<char>,
}

/// 语音术语表:替换规则加正确写法。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Glossary {
    /// 误识别写法长的在前:同一位置最具体的先命中。
    rules: Vec<Rule>,
    /// 正确写法(去重,长的在前),匹配用。
    targets: Vec<Vec<char>>,
    /// 正确写法(去重),按文件里出现的先后,下发给引擎用。
    ordered: Vec<String>,
}

impl Glossary {
    /// 解析 `voice-terms` 的文本。格式不对的行跳过。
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
                continue; // 有歧义
            }
            if !seen_wrong.insert(key) {
                continue;
            }
            glossary.rules.push(Rule {
                correct: correct.clone(),
                wrong: wrong.chars().collect(),
            });
        }
        // 稳定排序:同长度保持文件里的顺序。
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

    /// 改写全部已知的误识别写法。文字里已经有的正确写法保留(用词表里的写法),即使某个误识别写法是它的一部分:
    /// 误识别写法 `Hagi` 不会把 `HagiCode` 变成 `HagiCodeCode`。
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
                        replaced += 1; // 只有大小写不同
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

    /// 文字里出现了几个不同的正确写法。
    pub(crate) fn count_targets(&self, text: &str) -> usize {
        let chars: Vec<char> = text.chars().collect();
        self.targets
            .iter()
            .filter(|target| (0..chars.len()).any(|i| matches_at(&chars, i, target)))
            .count()
    }
}

/// `pat` 是否出现在 `text[i..]`(ASCII 字母不分大小写)。ASCII 单词的边缘不能落在更长的 ASCII 单词里面。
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

/// 热词表加术语表:一次读取得到的全部内容。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Vocabulary {
    glossary: Glossary,
    /// 热词,按文件里出现的先后,去重。
    hotwords: Vec<String>,
    /// 读音模糊匹配(决策 0036),由术语和热词建出。
    fuzzy: Fuzzy,
}

/// 引擎打分用的加分:引擎自己说对了术语,比被词表改对的得分更高。
const NATIVE_TERM_BONUS: u32 = 300;
const FIXED_TERM_BONUS: u32 = 100;
/// 读音模糊匹配改对的比精确替换改对的更不确定,加分更低。
const FUZZY_TERM_BONUS: u32 = 60;

/// 一路识别结果经过词表之后的样子。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Corrected {
    pub text: String,
    pub replaced: usize,
    /// 排序用的分:文字里的术语数乘加分。引擎自己说对的术语分高,靠词表改对的分低。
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

    /// 对一路识别结果做替换并算分。词表里没有可用规则时原样返回。
    /// `fuzzy` 为真时,精确替换之后再按读音把"像热词的片段"改成热词(决策 0036)。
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

    /// 只做读音模糊匹配(不做精确替换),`peers` 是同一段语音其他通道的文字,用来做共识保护(决策 0036)。
    /// 返回改写后的文字、处数和排序分的增量。多引擎在各路都拿到最终结果之后才调,所以和 [`Vocabulary::correct`] 分开。
    pub(crate) fn fuzzy_with_peers(&self, text: &str, peers: &[&str]) -> Corrected {
        let (text, fixed) = self.fuzzy.apply_with_peers(text, peers);
        Corrected {
            text,
            replaced: fixed,
            score: fixed as u32 * FUZZY_TERM_BONUS,
        }
    }

    /// 下发给引擎的词:术语的正确写法在前,热词在后,去重,最多 [`MAX_PHRASES`] 条。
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

/// 词表来源:一个目录,按文件变化重新读取。
///
/// `directory` 为 `None` 表示关闭词表(配置 `"off"`):永远是空词表。
#[derive(Debug)]
pub(crate) struct VocabularySource {
    directory: Option<PathBuf>,
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    vocabulary: Arc<Vocabulary>,
    /// 当前内容对应的文件签名;`None` 表示还没读过。
    signature: Option<Vec<(PathBuf, SystemTime, u64)>>,
    checked: Option<Instant>,
    /// 内容变化一次加一,下发给引擎时用来判断要不要再发。
    generation: u64,
}

impl VocabularySource {
    /// `setting` 是配置里的 `vocabulary_dir`:`None` 用默认位置,`"off"` 关闭,其余是目录。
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

    /// 当前词表和它的代号。文件变了就重新读;代号只在内容真的变化时加一。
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

/// 默认位置:`$XDG_DATA_HOME/pinshuo/vocabulary`(没有就用 `$HOME/.local/share/pinshuo/vocabulary`);
/// 它不存在、但台阶输入法的词表目录 `…/taijie-ime/vocabulary` 存在时,读台阶的(两个输入法共用词表)。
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

/// (类别, 文件路径),按类别和文件名排序。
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
        assert_eq!(g.apply("XHG Codex").text, "XHG Codex", "不在更长的 ASCII 单词里面替换");
        assert_eq!(g.apply("用HG Code吧").text, "用HagiCode吧", "汉字旁边算边缘");
    }

    #[test]
    fn a_correct_term_inside_the_text_survives_a_shorter_wrong_form() {
        let g = glossary("HagiCode | Hagi\n");
        let r = g.apply("HagiCode 和 Hagi");
        assert_eq!(r.text, "HagiCode 和 HagiCode");
        assert_eq!(r.replaced, 1, "已经正确的 HagiCode 不算被改写");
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
        // 没有变化:代号不变。
        let (_, g2) = source.current();
        assert_eq!(g2, g1);
        // 内容变化:下一次检查(RECHECK 过后)读到。
        std::thread::sleep(RECHECK + Duration::from_millis(50));
        fs::write(dir.join("hotwords/b.txt"), "热词 reci\n新词 xinci\n").unwrap();
        let (v3, g3) = source.current();
        assert_eq!(v3.phrases(), vec!["HagiCode", "热词", "新词"]);
        assert_eq!(g3, g1 + 1);
        fs::remove_dir_all(dir).ok();
    }

    /// 命令行(`pinshuo-config`)写的词表,Gateway 读得到。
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
        // 删掉之后也读不到了。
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
