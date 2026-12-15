//! 个人拼音词库 `lexicon.jsonl` 的列出、添加、调整、删除(决策 0037、0038)。格式和规则以 Gateway 为准
//! (`gateway/src/lexicon.rs`):
//!
//! - 第一行 `{"v":1}`,之后每行一条 `{"l":字母,"t":文字,"c":次数,"u":最近使用的 Unix 秒}`;
//!   `l` 是非空的小写 `a-z`,`t` 非空,`c > 0`;行按 (字母, 文字) 排序;文件不超过 64 MiB。
//! - 词库是"本机用户选过什么词"的记录,属于隐私:这个库不写日志,只在调用方明确要列出时才把内容交出去。
//! - 排名只用 `c >= 2` 的条目;得分是 `c × 0.5^(距今天数 / 半衰期)`。所以"调整"就是改次数和最近使用时间。
//!
//! 写文件要拿 `<文件>.lock` 的建议锁,和 Gateway 用的同一把。Gateway 运行时一直拿着它(它会定时把内存里的
//! 词库写回文件,这时改文件会被覆盖),所以拿不到锁就拒绝([`ConfigError::InUse`]),不硬写。读(列出)不要锁:
//! 文件总是整体改名替换,读到的要么是旧的、要么是新的。
//!
//! 文件存在但格式不对时一律不动([`ConfigError::Unreadable`]);Gateway 启动时会把它改名成 `.bak`,命令行不替它做这个决定。

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::error::ConfigError;

/// 文件格式版本,和 Gateway 的 `VERSION` 一致。
const VERSION: u64 = 1;
/// 文件上限,和 Gateway 一致:更大的当作格式不对。
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// 默认文件名(在数据目录 `pinshuo/` 下)。
pub const FILE_NAME: &str = "lexicon.jsonl";
/// 命令行添加条目时的默认次数:大于 Gateway 开始排名的门槛 2,又刚好是"首选"得分门槛的缺省值 5.0;
/// 之后随时间衰减,所以不是永久置顶。
pub const DEFAULT_COUNT: u32 = 5;
/// 批量导入的默认次数。比首位阈值(得分 5.0)低,所以导入的词能参与排序和补词,但一次导入不会让它们直接成为首选;
/// 用户之后真的选它,次数会继续涨。
pub const IMPORT_COUNT: u32 = 3;
/// 批量导入允许的最大次数:再大就越过首位阈值了(决策 0037),要那样请用单条添加。
pub const IMPORT_MAX_COUNT: u32 = 4;

/// 一条词库条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// 消耗的拼音字母(小写,没有撇号)。
    pub letters: String,
    pub text: String,
    pub count: u32,
    /// 最近使用的时间,Unix 秒。
    pub last_used: u64,
}

/// 添加(或调整)的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Added {
    Created,
    /// 已有同一条目,次数和时间被改成了新的;这里是改之前的。
    Updated {
        count: u32,
        last_used: u64,
    },
}

type Key = (String, String);
type Entries = HashMap<Key, (u32, u64)>;

/// 默认词库路径,与 Gateway 的 `path_from_setting(None)` 一致:`$XDG_DATA_HOME/pinshuo/lexicon.jsonl`,
/// 没有就 `$HOME/.local/share/pinshuo/lexicon.jsonl`。
pub fn default_path_from(xdg_data_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    let base = match xdg_data_home.filter(|v| !v.is_empty()) {
        Some(xdg) => PathBuf::from(xdg),
        None => PathBuf::from(home.filter(|v| !v.is_empty())?).join(".local/share"),
    };
    Some(base.join("pinshuo").join(FILE_NAME))
}

/// 按进程环境算默认路径。
pub fn default_path() -> Option<PathBuf> {
    let var = |name: &str| std::env::var(name).ok();
    default_path_from(var("XDG_DATA_HOME").as_deref(), var("HOME").as_deref())
}

/// 把用户写的拼音字母化成词库里的写法:去掉空白和撇号,大写变小写,`ü` 还原成按键 `v`
/// (与 Gateway 比较预编辑字母的写法一致,否则同一个词会成为两条)。别的字符拒绝。
pub fn normalize_letters(input: &str) -> Result<String, ConfigError> {
    let mut out = String::new();
    for c in input.chars() {
        match c {
            c if c.is_ascii_alphabetic() => out.push(c.to_ascii_lowercase()),
            'ü' | 'Ü' => out.push('v'),
            '\'' | '’' => {}
            c if c.is_whitespace() => {}
            other => {
                return Err(invalid(
                    "拼音字母",
                    format!("只能是 a-z(可带撇号、空格),不能有 {other:?}"),
                ))
            }
        }
    }
    if out.is_empty() {
        return Err(invalid("拼音字母", "不能为空".into()));
    }
    Ok(out)
}

/// 检查文字能不能进词库。规则取自 Gateway 的学习门槛里"与具体配置无关"的部分:
/// 至少两个字(单字引擎自己有)、不是纯 ASCII(那是在打英文)、不含空白和控制字符。
/// 字数上限 `lexicon_max_chars` 是 Gateway 配置,命令行不替它拦;超过它的条目照样排名,只是学不到这样长的新词。
pub fn check_text(text: &str) -> Result<(), ConfigError> {
    if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid("词库里的文字", "不能含空白和控制字符".into()));
    }
    if text.chars().count() < 2 {
        return Err(invalid("词库里的文字", "至少两个字".into()));
    }
    if text.is_ascii() {
        return Err(invalid("词库里的文字", "不能全是 ASCII 字符".into()));
    }
    Ok(())
}

/// 批量导入文件里的一条:已规范化的拼音字母和词。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportItem {
    pub letters: String,
    pub text: String,
}

/// 一行不合法的原因。`line` 从 1 算起。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportProblem {
    pub line: usize,
    pub reason: String,
}

/// 解析导入文件(格式同决策 0008 的热词文件):每行 `词 拼音`,词和拼音之间用空白隔开,拼音可以含空格和撇号;
/// 空行和 `#` 开头的行跳过。同一个 (拼音, 词) 只留第一条。有任何一行不合法就整体不收,返回全部问题,不写任何东西。
pub fn parse_import(input: &str) -> Result<Vec<ImportItem>, Vec<ImportProblem>> {
    let mut items: Vec<ImportItem> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut problems = Vec::new();
    for (i, raw) in input.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let text = parts.next().unwrap_or_default();
        let pinyin = parts.next().unwrap_or_default().trim();
        let parsed = (|| {
            if pinyin.is_empty() {
                return Err("缺拼音,每行要写成 `词 拼音`".to_string());
            }
            check_text(text).map_err(|e| e.to_string())?;
            let letters = normalize_letters(pinyin).map_err(|e| e.to_string())?;
            Ok(ImportItem {
                letters,
                text: text.to_string(),
            })
        })();
        match parsed {
            Ok(item) => {
                if seen.insert((item.letters.clone(), item.text.clone())) {
                    items.push(item);
                }
            }
            Err(reason) => problems.push(ImportProblem {
                line: i + 1,
                reason,
            }),
        }
    }
    if problems.is_empty() {
        Ok(items)
    } else {
        Err(problems)
    }
}

fn invalid(what: &'static str, reason: String) -> ConfigError {
    ConfigError::InvalidEntry { what, reason }
}

/// 一份词库文件。
#[derive(Debug, Clone)]
pub struct Lexicon {
    path: PathBuf,
}

impl Lexicon {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// 默认路径;环境里没有 `XDG_DATA_HOME` 和 `HOME` 时报错,要明确指定。
    pub fn from_env() -> Result<Self, ConfigError> {
        default_path()
            .map(Self::new)
            .ok_or(ConfigError::NoDirectory {
                what: "个人拼音词库的位置",
                hint: "设置 XDG_DATA_HOME 或 HOME,或用 --lexicon-file 指定",
            })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 全部条目,按 (字母, 文字) 排序。文件不存在是空。不要锁。
    pub fn list(&self) -> Result<Vec<Row>, ConfigError> {
        Ok(into_rows(self.read()?))
    }

    /// 添加或调整一条:没有就新建,有就把次数改成 `count`;两种情况最近使用时间都记成 `now`(Unix 秒)。
    pub fn add(
        &self,
        letters: &str,
        text: &str,
        count: u32,
        now: u64,
    ) -> Result<Added, ConfigError> {
        let letters = normalize_letters(letters)?;
        check_text(text)?;
        if count == 0 {
            return Err(invalid("次数", "必须大于 0(要删除用 remove)".into()));
        }
        self.modify(true, |entries| {
            let old = entries.insert((letters, text.to_string()), (count, now));
            let outcome = match old {
                None => Added::Created,
                Some((count, last_used)) => Added::Updated { count, last_used },
            };
            (outcome, true)
        })
    }

    /// 删掉文字等于 `text` 的条目;给了 `letters` 就只删字母也相同的那一条。返回删了几条(0 不写文件)。
    pub fn remove(&self, text: &str, letters: Option<&str>) -> Result<usize, ConfigError> {
        let letters = letters.map(normalize_letters).transpose()?;
        if !self.path.exists() {
            return Ok(0);
        }
        self.modify(false, |entries| {
            let before = entries.len();
            entries
                .retain(|(l, t), _| !(t == text && letters.as_ref().is_none_or(|want| want == l)));
            let removed = before - entries.len();
            (removed, removed > 0)
        })
    }

    /// 清空,返回清掉几条(文件本来没有条目就不写)。
    pub fn clear(&self) -> Result<usize, ConfigError> {
        if !self.path.exists() {
            return Ok(0);
        }
        self.modify(false, |entries| {
            let removed = entries.len();
            entries.clear();
            (removed, removed > 0)
        })
    }

    // -----------------------------------------------------------------------

    fn io(&self, source: io::Error) -> ConfigError {
        ConfigError::Io {
            path: self.path.clone(),
            source,
        }
    }

    fn unreadable(&self) -> ConfigError {
        ConfigError::Unreadable {
            path: self.path.clone(),
        }
    }

    /// 读文件;不存在是空,格式不对是 `Unreadable`。规则和 Gateway 的 `read_file` 一致。
    fn read(&self) -> Result<Entries, ConfigError> {
        let meta = match fs::metadata(&self.path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Entries::new()),
            Err(e) => return Err(self.io(e)),
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return Err(self.unreadable());
        }
        let text = fs::read_to_string(&self.path).map_err(|e| match e.kind() {
            io::ErrorKind::InvalidData => self.unreadable(),
            _ => self.io(e),
        })?;
        parse(&text).ok_or_else(|| self.unreadable())
    }

    /// 拿锁、读、改、写回。`f` 返回 (结果, 有没有改动),没改动不写文件。`create` 为真时目录和锁文件不存在就建。
    fn modify<T>(
        &self,
        create: bool,
        f: impl FnOnce(&mut Entries) -> (T, bool),
    ) -> Result<T, ConfigError> {
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            if !dir.exists() && create {
                crate::create_dir_private(dir).map_err(|e| self.io(e))?;
            }
        }
        let _lock = self.lock()?;
        let mut entries = self.read()?;
        let (result, changed) = f(&mut entries);
        if changed {
            self.write(&entries).map_err(|e| self.io(e))?;
        }
        Ok(result)
    }

    /// `<文件>.lock` 的建议锁。已被别人(Gateway)拿着是 `InUse`。放开靠 `File` 被丢掉。
    fn lock(&self) -> Result<File, ConfigError> {
        let mut name = self.path.as_os_str().to_owned();
        name.push(".lock");
        let mut options = OpenOptions::new();
        options.create(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(PathBuf::from(name)).map_err(|e| self.io(e))?;
        file.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => ConfigError::InUse(self.path.clone()),
            fs::TryLockError::Error(e) => self.io(e),
        })?;
        Ok(file)
    }

    /// 先写同目录的 `<文件>.tmp`(0600),再改名替换。和 Gateway 的 `write_file` 一样,所以字节上等价。
    fn write(&self, entries: &Entries) -> io::Result<()> {
        let mut tmp_name = self.path.as_os_str().to_owned();
        tmp_name.push(".tmp");
        let tmp = PathBuf::from(tmp_name);
        let mut options = OpenOptions::new();
        options.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = (|| {
            let mut out = BufWriter::new(options.open(&tmp)?);
            writeln!(out, "{}", json!({ "v": VERSION }))?;
            for row in into_rows(entries.clone()) {
                writeln!(
                    out,
                    "{}",
                    json!({ "l": row.letters, "t": row.text, "c": row.count, "u": row.last_used })
                )?;
            }
            out.flush()?;
            out.get_ref().sync_all()?;
            fs::rename(&tmp, &self.path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}

fn into_rows(entries: Entries) -> Vec<Row> {
    let mut rows: Vec<Row> = entries
        .into_iter()
        .map(|((letters, text), (count, last_used))| Row {
            letters,
            text,
            count,
            last_used,
        })
        .collect();
    rows.sort_by(|a, b| (&a.letters, &a.text).cmp(&(&b.letters, &b.text)));
    rows
}

/// 解析整个文件;任何一处不合规就是 `None`(和 Gateway 一样,不挑着读)。
fn parse(text: &str) -> Option<Entries> {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let header: Value = serde_json::from_str(lines.next()?).ok()?;
    if header.get("v").and_then(Value::as_u64) != Some(VERSION) {
        return None;
    }
    let mut entries = Entries::new();
    for line in lines {
        let row: Value = serde_json::from_str(line).ok()?;
        let letters = row.get("l")?.as_str()?;
        let text = row.get("t")?.as_str()?;
        let count = row.get("c")?.as_u64()?;
        let last_used = row.get("u")?.as_u64()?;
        if letters.is_empty()
            || !letters.bytes().all(|b| b.is_ascii_lowercase())
            || text.is_empty()
            || count == 0
        {
            return None;
        }
        entries.insert(
            (letters.to_string(), text.to_string()),
            (u32::try_from(count).unwrap_or(u32::MAX), last_used),
        );
    }
    Some(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn lex() -> (tempfile::TempDir, Lexicon) {
        let dir = tempfile::tempdir().unwrap();
        let lexicon = Lexicon::new(dir.path().join("sub/lexicon.jsonl"));
        (dir, lexicon)
    }

    #[test]
    fn default_path_follows_the_gateway() {
        assert_eq!(
            default_path_from(Some("/d"), Some("/h")),
            Some(PathBuf::from("/d/pinshuo/lexicon.jsonl"))
        );
        assert_eq!(
            default_path_from(Some(""), Some("/h")),
            Some(PathBuf::from("/h/.local/share/pinshuo/lexicon.jsonl"))
        );
        assert_eq!(default_path_from(None, None), None);
    }

    #[test]
    fn letters_are_normalized_like_the_gateway_does() {
        assert_eq!(normalize_letters("Pin'Shuo").unwrap(), "pinshuo");
        assert_eq!(normalize_letters(" pin shuo ").unwrap(), "pinshuo");
        assert_eq!(normalize_letters("nü").unwrap(), "nv");
        assert!(normalize_letters("").is_err());
        assert!(normalize_letters("''").is_err());
        assert!(normalize_letters("pin1shuo").is_err());
        assert!(normalize_letters("拼说").is_err());
    }

    #[test]
    fn text_must_look_like_a_learnable_word() {
        assert!(check_text("拼说").is_ok());
        assert!(check_text("拼").is_err());
        assert!(check_text("pinshuo").is_err());
        assert!(check_text("拼 说").is_err());
        assert!(check_text("拼\n说").is_err());
        assert!(check_text("").is_err());
        // 中英混合不算纯 ASCII。
        assert!(check_text("拼说IME").is_ok());
    }

    #[test]
    fn a_missing_file_is_an_empty_lexicon_and_stays_missing() {
        let (_dir, lexicon) = lex();
        assert!(lexicon.list().unwrap().is_empty());
        assert_eq!(lexicon.remove("拼说", None).unwrap(), 0);
        assert_eq!(lexicon.clear().unwrap(), 0);
        assert!(!lexicon.path().exists());
    }

    #[test]
    fn add_creates_then_adjusts_and_the_file_has_the_gateway_format() {
        let (_dir, lexicon) = lex();
        assert_eq!(
            lexicon.add("pin'shuo", "拼说", 5, NOW).unwrap(),
            Added::Created
        );
        assert_eq!(
            lexicon.add("pinshuo", "拼说", 9, NOW + 10).unwrap(),
            Added::Updated {
                count: 5,
                last_used: NOW
            }
        );
        lexicon.add("ceshi", "测试", 2, NOW).unwrap();
        let rows = lexicon.list().unwrap();
        assert_eq!(
            rows,
            vec![
                Row {
                    letters: "ceshi".into(),
                    text: "测试".into(),
                    count: 2,
                    last_used: NOW
                },
                Row {
                    letters: "pinshuo".into(),
                    text: "拼说".into(),
                    count: 9,
                    last_used: NOW + 10
                },
            ]
        );
        let text = fs::read_to_string(lexicon.path()).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            lines,
            vec![
                json!({"v": 1}),
                json!({"l": "ceshi", "t": "测试", "c": 2, "u": NOW}),
                json!({"l": "pinshuo", "t": "拼说", "c": 9, "u": NOW + 10}),
            ]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(lexicon.path()), 0o600);
            assert_eq!(mode(lexicon.path().parent().unwrap()), 0o700);
        }
        // 没有临时文件残留。
        assert!(!lexicon.path().with_extension("jsonl.tmp").exists());
    }

    #[test]
    fn bad_entries_are_refused_and_nothing_is_written() {
        let (_dir, lexicon) = lex();
        assert!(lexicon.add("pinshuo", "拼说", 0, NOW).is_err());
        assert!(lexicon.add("pinshuo", "a", 3, NOW).is_err());
        assert!(lexicon.add("pin1", "拼说", 3, NOW).is_err());
        assert!(!lexicon.path().exists());
    }

    #[test]
    fn remove_by_text_and_optionally_by_letters() {
        let (_dir, lexicon) = lex();
        lexicon.add("pinshuo", "拼说", 5, NOW).unwrap();
        lexicon.add("pinsuo", "拼说", 5, NOW).unwrap();
        lexicon.add("ceshi", "测试", 5, NOW).unwrap();
        assert_eq!(lexicon.remove("拼说", Some("pin'suo")).unwrap(), 1);
        assert_eq!(lexicon.list().unwrap().len(), 2);
        assert_eq!(lexicon.remove("拼说", None).unwrap(), 1);
        assert_eq!(lexicon.remove("拼说", None).unwrap(), 0);
        assert_eq!(lexicon.clear().unwrap(), 1);
        assert!(lexicon.list().unwrap().is_empty());
    }

    #[test]
    fn writing_is_refused_while_someone_holds_the_lock_but_reading_is_not() {
        let (_dir, lexicon) = lex();
        lexicon.add("pinshuo", "拼说", 5, NOW).unwrap();
        let before = fs::read_to_string(lexicon.path()).unwrap();
        let _gateway = lexicon.lock().unwrap();
        for result in [
            lexicon.add("ceshi", "测试", 5, NOW).map(|_| ()),
            lexicon.remove("拼说", None).map(|_| ()),
            lexicon.clear().map(|_| ()),
        ] {
            assert!(matches!(result, Err(ConfigError::InUse(_))), "{result:?}");
        }
        assert_eq!(lexicon.list().unwrap().len(), 1);
        assert_eq!(fs::read_to_string(lexicon.path()).unwrap(), before);
    }

    #[test]
    fn an_unparsable_file_is_never_touched() {
        let (_dir, lexicon) = lex();
        fs::create_dir_all(lexicon.path().parent().unwrap()).unwrap();
        for bad in [
            "not json\n",
            "{\"v\":2}\n",
            "{\"v\":1}\n{\"l\":\"Pin\",\"t\":\"拼说\",\"c\":1,\"u\":1}\n",
            "{\"v\":1}\n{\"l\":\"pin\",\"t\":\"拼说\",\"c\":0,\"u\":1}\n",
            "{\"v\":1}\n{\"l\":\"pin\",\"t\":\"拼说\",\"c\":1}\n",
            "",
        ] {
            fs::write(lexicon.path(), bad).unwrap();
            assert!(matches!(
                lexicon.list(),
                Err(ConfigError::Unreadable { .. })
            ));
            assert!(matches!(
                lexicon.add("pinshuo", "拼说", 5, NOW),
                Err(ConfigError::Unreadable { .. })
            ));
            assert!(matches!(
                lexicon.clear(),
                Err(ConfigError::Unreadable { .. })
            ));
            assert_eq!(fs::read_to_string(lexicon.path()).unwrap(), bad);
        }
    }
    #[test]
    fn import_parses_word_and_pinyin_lines() {
        let input = "# 注释\n\n拼说 pin shuo\n  测试\tCe'Shi  \n拼说 pinshuo\n";
        let items = parse_import(input).unwrap();
        assert_eq!(
            items,
            vec![
                ImportItem {
                    letters: "pinshuo".into(),
                    text: "拼说".into()
                },
                ImportItem {
                    letters: "ceshi".into(),
                    text: "测试".into()
                },
            ],
            "同一条只留一次,拼音按词库的写法规范化"
        );
    }

    #[test]
    fn import_rejects_the_whole_file_and_lists_every_bad_line() {
        let input = "拼说 pinshuo\n只有词\nabc abc\n单 dan\n好词 hao3ci\n";
        let problems = parse_import(input).unwrap_err();
        let lines: Vec<usize> = problems.iter().map(|p| p.line).collect();
        assert_eq!(lines, vec![2, 3, 4, 5]);
        assert!(problems[0].reason.contains("缺拼音"));
    }
}
