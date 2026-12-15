//! 个人拼音词库(决策 0037):Gateway 自己持有、对每个拼音后端一视同仁的"用户明确选过哪些词"。
//!
//! 键是 `(letters, text)`:`letters` 是候选消耗的那段规范化字母(与融合比较预编辑用的同一个 `letters()`),
//! `text` 是上屏的文字;值是 `{count, last_used}`。得分 `count × 0.5^(距上次使用的天数 / 半衰期)`。
//!
//! 边界:
//! - **唯一写入口是 [`Lexicon::consider`]。** 学习门都在里面:会话标了不学、纯 ASCII、少于 2 个字、等于字母回显、
//!   超过最大长度、字母为空都拒绝。调用点只有拼音选词确认之后的成功分支。
//! - **第一次选词只记录,不起作用。** [`Lexicon::matches`] 只给出 `count >= 2` 的条目。
//! - **本机、不外发、不进日志。** 日志只有数量和状态(经 [`note`]),不含学到的文字和为它打的字母。文件 0600、目录 0700。
//! - **读写不互相等。** 查词只拿读锁、只复制匹配的条目;落盘是后台任务,最多每 [`FLUSH_DELAY`] 一次,先写临时文件再改名,
//!   不持锁做 I/O。
//! - **旁边有一把建议锁**(`<文件>.lock`)。Gateway 活着时一直持有;离线的删除命令拿不到锁就拒绝,
//!   第二个 Gateway 拿不到锁就只用内存,不去覆盖文件。
//! - **损坏的文件**改名成 `.bak`,从空词库开始,不覆盖。

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::config::{GatewaySection, InjectMode};

/// 文件格式版本。
const VERSION: u64 = 1;
/// 从第几次选词起条目才起作用(排序和补入)。
pub(crate) const MIN_COUNT: u32 = 2;
/// 个人加分的系数:`bonus = min(1, BONUS_PER_SCORE × score)`。`score = 2` 正好是 0022 的最小加分 0.2。
const BONUS_PER_SCORE: f64 = 0.1;
/// 个人加分的上限。
const MAX_BONUS: f64 = 1.0;
/// 撤销最近一次写入的时间窗口。
pub(crate) const ROLLBACK_WINDOW: Duration = Duration::from_secs(5);
/// 后台落盘的合并间隔:第一次变化之后等这么久再写,期间的变化合并成一次。
const FLUSH_DELAY: Duration = Duration::from_secs(2);
const SECS_PER_DAY: f64 = 86_400.0;
/// 单个文件最多读多少字节;更大的当作损坏。
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// 词库的参数,来自 `[gateway]` 配置。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Settings {
    pub capacity: usize,
    pub half_life_days: f64,
    pub max_chars: usize,
    pub first_threshold: f64,
    pub inject: InjectMode,
    pub inject_limit: usize,
    pub self_learning_factor: f64,
    /// 句内修正(决策 0044)。
    pub correct: bool,
}

impl Settings {
    pub fn from_config(section: &GatewaySection) -> Self {
        Self {
            capacity: section.lexicon_capacity as usize,
            half_life_days: f64::from(section.lexicon_half_life_days),
            max_chars: section.lexicon_max_chars as usize,
            first_threshold: section.lexicon_first_threshold,
            inject: section.lexicon_inject,
            inject_limit: DEFAULT_INJECT_LIMIT,
            self_learning_factor: section.lexicon_self_learning_factor,
            correct: section.lexicon_correct,
        }
    }
}

/// 每次组合最多补入几个候选。
pub(crate) const DEFAULT_INJECT_LIMIT: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Entry {
    count: u32,
    last_used: u64,
}

type Key = (String, String);

#[derive(Debug, Default)]
struct State {
    entries: HashMap<Key, Entry>,
    /// 内存里有还没落盘的变化。
    dirty: bool,
    /// 每次写入(学习、回滚、删除、清空)加一;回滚只认最近一次。
    seq: u64,
}

/// 管理接口添加或调整的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upserted {
    /// 规范化后的字母。
    pub letters: String,
    /// 调整已有条目时,改之前的 (次数, 最近使用);`None` 是新建。
    pub previous: Option<(u32, u64)>,
}

/// 管理接口添加条目被拒绝的原因。不带词本身。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum UpsertError {
    #[error("拼音只能是 a-z(可带撇号和空格)且不能为空")]
    Letters,
    #[error("文字至少两个字,不能全是 ASCII,不能含空白和控制字符")]
    Text,
    #[error("次数必须大于 0")]
    Count,
}

/// 一次写入的回执:会话留着它,用来在窗口内撤销。
#[derive(Debug, Clone)]
pub(crate) struct Receipt {
    key: Key,
    /// 写入之前的条目;`None` 表示这次写入新建了它。
    prev: Option<Entry>,
    seq: u64,
    at: Instant,
}

/// 视图里的一个匹配条目:消耗的字母数、文字、次数、得分。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Match {
    pub consumed: u32,
    pub text: String,
    pub count: u32,
    pub score: f64,
}

/// 一条可用于句内修正的词库条目(决策 0044)。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Span {
    /// 规范化后的字母(小写、无撇号)。
    pub letters: String,
    pub text: String,
    pub score: f64,
}

/// 一个候选的个人信号。`score` 与 `bonus` 都已按自学习后端的系数缩放过。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Personal {
    pub score: f64,
    /// 个人加分;低于最小加分的衰减条目为 0。
    pub bonus: f64,
    /// 是补入的候选(没有引擎来源):不按个人加分在组内排序,只可能经首位规则取代首项。
    pub injected: bool,
}

/// 一次 `fuse` 用的个人视图:快照,`rerank` 因此保持纯函数。
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PersonalView {
    entries: HashMap<(u32, String), Personal>,
    /// 个人得分不低于它才可能取代首项。
    pub first_threshold: f64,
}

impl PersonalView {
    pub fn new(first_threshold: f64) -> Self {
        Self {
            entries: HashMap::new(),
            first_threshold,
        }
    }

    pub fn insert(&mut self, consumed: u32, text: &str, personal: Personal) {
        self.entries.insert((consumed, text.to_string()), personal);
    }

    pub fn get(&self, consumed: u32, text: &str) -> Option<&Personal> {
        self.entries.get(&(consumed, text.to_string()))
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// 把得分换成个人加分:`min(1, 0.1 × score)`;低于 0022 的最小加分(0.2)的衰减条目为 0。
pub(crate) fn bonus_of(score: f64) -> f64 {
    let bonus = (BONUS_PER_SCORE * score).min(MAX_BONUS);
    if bonus < crate::frontend::MIN_BONUS {
        0.0
    } else {
        bonus
    }
}

/// 个人词库。
pub(crate) struct Lexicon {
    settings: Settings,
    state: RwLock<State>,
    /// 落盘的文件;`None` 为只用内存。
    path: Option<PathBuf>,
    /// 持有的建议锁。`None`:没有文件,或这个文件被别的进程占着(这时不写,以免互相覆盖)。
    lock: Option<File>,
    wake: Arc<tokio::sync::Notify>,
}

impl fmt::Debug for Lexicon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 只有数量和状态,不含条目。
        f.debug_struct("Lexicon")
            .field("entries", &self.len())
            .field("persisted", &self.lock.is_some())
            .finish()
    }
}

impl Lexicon {
    /// 一个只用内存的词库(`lexicon_path = "off"`,测试)。
    pub fn in_memory(settings: Settings) -> Arc<Self> {
        Arc::new(Self {
            settings,
            state: RwLock::new(State::default()),
            path: None,
            lock: None,
            wake: Arc::new(tokio::sync::Notify::new()),
        })
    }

    /// 打开(必要时建立)文件上的词库:建 0700 目录,拿建议锁,读文件。文件损坏改名成 `.bak`,从空词库开始。
    /// 拿不到锁(别的 Gateway 在用)就只用内存。任何失败都不让 Gateway 起不来。
    pub fn open(settings: Settings, path: Option<PathBuf>) -> Arc<Self> {
        let Some(path) = path else {
            return Self::in_memory(settings);
        };
        if let Err(error) = ensure_dir(&path) {
            note(&format!("词库目录建不了({}),这次只用内存", error.kind()));
            return Self::in_memory(settings);
        }
        let lock = match acquire_lock(&path) {
            Ok(lock) => Some(lock),
            Err(error) => {
                note(&format!("词库文件正被占用或锁不了({}),这次只用内存", error.kind()));
                None
            }
        };
        let mut entries = HashMap::new();
        if lock.is_some() {
            match read_file(&path) {
                Ok(Some(loaded)) => entries = loaded,
                Ok(None) => {}
                Err(()) => {
                    let bak = backup_path(&path);
                    match fs::rename(&path, &bak) {
                        Ok(()) => note("词库文件无法解析,已改名保留为 .bak,从空词库开始"),
                        Err(error) => note(&format!(
                            "词库文件无法解析,改名保留也失败({}),这次不写文件",
                            error.kind()
                        )),
                    }
                }
            }
        }
        let lexicon = Self {
            settings,
            state: RwLock::new(State {
                entries,
                dirty: false,
                seq: 0,
            }),
            path: Some(path),
            lock,
            wake: Arc::new(tokio::sync::Notify::new()),
        };
        // 文件里的条目比容量多(配置调小过):留得分最高的。
        lexicon.trim_to_capacity(unix_now());
        let count = lexicon.len();
        if count > 0 {
            note(&format!("词库已读入 {count} 条"));
        }
        Arc::new(lexicon)
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn len(&self) -> usize {
        self.read().entries.len()
    }

    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state.write().unwrap_or_else(|e| e.into_inner())
    }

    /// 得分:`count × 0.5^(天数 / 半衰期)`。`now` 早于 `last_used` 时不衰减。
    fn score_of(&self, entry: &Entry, now: u64) -> f64 {
        score(entry, now, self.settings.half_life_days)
    }

    // -----------------------------------------------------------------------
    // 学习:唯一的写入口
    // -----------------------------------------------------------------------

    /// 学习一次明确的选词。`letters` 是候选消耗的那段字母(会再规范化),`text` 是上屏的文字,`no_learn` 是会话标了不学。
    /// 通过全部学习门才写入,返回这次写入的回执;被拒绝返回 `None`。
    pub fn consider(&self, letters: &str, text: &str, no_learn: bool) -> Option<Receipt> {
        self.consider_at(letters, text, no_learn, unix_now(), Instant::now())
    }

    pub(crate) fn consider_at(
        &self,
        letters: &str,
        text: &str,
        no_learn: bool,
        now: u64,
        at: Instant,
    ) -> Option<Receipt> {
        if no_learn {
            return None;
        }
        let letters = crate::frontend::letters(letters);
        if letters.is_empty() || text.is_ascii() {
            return None;
        }
        let chars = text.chars().count();
        if chars < 2 || chars > self.settings.max_chars {
            return None;
        }
        // 拼音回显(含 ü 的写法)不学。
        if crate::frontend::letters(text) == letters {
            return None;
        }
        let key = (letters, text.to_string());
        let mut state = self.write();
        let prev = state.entries.get(&key).copied();
        let mut evicted = 0usize;
        if prev.is_none() {
            // 满了先淘汰得分最低的旧条目,新条目才进来。
            while state.entries.len() >= self.settings.capacity.max(1) {
                if !evict_lowest(&mut state.entries, now, self.settings.half_life_days) {
                    break;
                }
                evicted += 1;
            }
        }
        let entry = Entry {
            count: prev.map_or(1, |p| p.count.saturating_add(1)),
            last_used: now,
        };
        state.entries.insert(key.clone(), entry);
        state.seq += 1;
        state.dirty = true;
        let seq = state.seq;
        drop(state);
        if evicted > 0 {
            note(&format!("词库满了,淘汰了 {evicted} 条得分最低的"));
        }
        self.wake.notify_one();
        Some(Receipt {
            key,
            prev,
            seq,
            at,
        })
    }

    /// 撤销最近一次写入:新建的删掉,重复的恢复到写入之前。只认最近一次写入、只在 [`ROLLBACK_WINDOW`] 内。
    /// 之间有过别的写入(包括删除、清空)、超过窗口、条目已经不在,都不动,返回 `false`。
    pub fn rollback(&self, receipt: &Receipt) -> bool {
        self.rollback_at(receipt, Instant::now())
    }

    pub(crate) fn rollback_at(&self, receipt: &Receipt, now: Instant) -> bool {
        if now.saturating_duration_since(receipt.at) > ROLLBACK_WINDOW {
            return false;
        }
        let mut state = self.write();
        if state.seq != receipt.seq || !state.entries.contains_key(&receipt.key) {
            return false;
        }
        match receipt.prev {
            Some(prev) => {
                state.entries.insert(receipt.key.clone(), prev);
            }
            None => {
                state.entries.remove(&receipt.key);
            }
        }
        state.seq += 1;
        state.dirty = true;
        drop(state);
        self.wake.notify_one();
        true
    }

    // -----------------------------------------------------------------------
    // 删除
    // -----------------------------------------------------------------------

    /// 删掉所有文字等于 `text` 的条目(不论字母)。返回删了几条。
    pub fn forget(&self, text: &str) -> usize {
        self.forget_entry(text, None)
    }

    /// 删掉文字等于 `text` 的条目;给了 `letters`(已规范化)就只删字母也相同的那一条。返回删了几条。
    pub fn forget_entry(&self, text: &str, letters: Option<&str>) -> usize {
        let mut state = self.write();
        let before = state.entries.len();
        state
            .entries
            .retain(|(l, t), _| !(t == text && letters.is_none_or(|want| want == l)));
        let removed = before - state.entries.len();
        if removed > 0 {
            state.seq += 1;
            state.dirty = true;
        }
        drop(state);
        if removed > 0 {
            note(&format!("词库删除了 {removed} 条"));
            self.wake.notify_one();
        }
        removed
    }

    // -----------------------------------------------------------------------
    // 管理接口(决策 0041):列出、添加或调整。只由 AdminService 调用,不经过学习门槛
    // -----------------------------------------------------------------------

    /// 词库有没有文件(拿到了锁):`false` 是只用内存,Gateway 退出后内容就没了。
    pub fn is_persisted(&self) -> bool {
        self.path.is_some() && self.lock.is_some()
    }

    /// 全部条目 `(字母, 文字, 次数, 最近使用)`,按 (字母, 文字) 排序。
    pub fn snapshot(&self) -> Vec<(String, String, u32, u64)> {
        let mut rows: Vec<_> = self
            .read()
            .entries
            .iter()
            .map(|((l, t), e)| (l.clone(), t.clone(), e.count, e.last_used))
            .collect();
        rows.sort();
        rows
    }

    /// 添加,或把已有同一条的次数改成 `count`;最近使用时间记成现在。不满足收录条件的拒绝,错误里不带词。
    /// 收录条件和学习门槛里与配置无关的部分一致:字母只能是拼音字母(可带撇号和空白),文字至少两个字、不含空白和控制字符、
    /// 不是纯 ASCII;`count` 大于 0。字数上限 `max_chars` 只限制自动学习,这里不拦。
    pub fn upsert(&self, letters: &str, text: &str, count: u32) -> Result<Upserted, UpsertError> {
        self.upsert_at(letters, text, count, unix_now())
    }

    pub(crate) fn upsert_at(
        &self,
        letters: &str,
        text: &str,
        count: u32,
        now: u64,
    ) -> Result<Upserted, UpsertError> {
        if count == 0 {
            return Err(UpsertError::Count);
        }
        if letters
            .chars()
            .any(|c| !(crate::frontend::is_pinyin_letter(c) || c == '\'' || c == '’' || c.is_whitespace()))
        {
            return Err(UpsertError::Letters);
        }
        let letters = crate::frontend::letters(letters);
        if letters.is_empty() {
            return Err(UpsertError::Letters);
        }
        if text.chars().any(|c| c.is_whitespace() || c.is_control())
            || text.chars().count() < 2
            || text.is_ascii()
        {
            return Err(UpsertError::Text);
        }
        let mut state = self.write();
        let previous = state
            .entries
            .insert((letters.clone(), text.to_string()), Entry { count, last_used: now });
        state.seq += 1;
        state.dirty = true;
        drop(state);
        // 超过容量时丢得分最低的(刚加的得分最高,除非容量已经塞满比它还高的)。
        self.trim_to_capacity(now);
        note("词库经管理接口添加或调整了 1 条");
        self.wake.notify_one();
        Ok(Upserted {
            letters,
            previous: previous.map(|e| (e.count, e.last_used)),
        })
    }

    /// 清空。返回清掉几条。
    pub fn clear(&self) -> usize {
        let mut state = self.write();
        let removed = state.entries.len();
        state.entries.clear();
        state.seq += 1;
        state.dirty = true;
        drop(state);
        note(&format!("词库已清空({removed} 条)"));
        self.wake.notify_one();
        removed
    }

    // -----------------------------------------------------------------------
    // 查词
    // -----------------------------------------------------------------------

    /// 字母是 `preedit_letters` 前缀、`count >= 2` 的条目,得分从高到低。只拿读锁,只复制匹配的。
    pub fn matches(&self, preedit_letters: &str) -> Vec<Match> {
        self.matches_at(preedit_letters, unix_now())
    }

    pub(crate) fn matches_at(&self, preedit_letters: &str, now: u64) -> Vec<Match> {
        let wanted = crate::frontend::letters(preedit_letters);
        if wanted.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<Match> = {
            let state = self.read();
            state
                .entries
                .iter()
                .filter(|((letters, _), entry)| {
                    entry.count >= MIN_COUNT && wanted.starts_with(letters.as_str())
                })
                .map(|((letters, text), entry)| Match {
                    consumed: letters.len() as u32,
                    text: text.clone(),
                    count: entry.count,
                    score: self.score_of(entry, now),
                })
                .collect()
        };
        found.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(b.consumed.cmp(&a.consumed))
                .then(a.text.cmp(&b.text))
        });
        found
    }

    /// 句内修正用:`count >= 2`、字母出现在 `wanted` 里(但不等于整个预编辑,那是补入的事)、
    /// 得分还没衰减到没有加分的条目,得分从高到低。只拿读锁,只复制匹配的。
    pub(crate) fn spans_in(&self, wanted: &str, now: u64) -> Vec<Span> {
        if wanted.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<Span> = {
            let state = self.read();
            state
                .entries
                .iter()
                .filter(|((letters, _), entry)| {
                    entry.count >= MIN_COUNT
                        && letters.len() < wanted.len()
                        && wanted.contains(letters.as_str())
                })
                .map(|((letters, text), entry)| Span {
                    letters: letters.clone(),
                    text: text.clone(),
                    score: self.score_of(entry, now),
                })
                .collect()
        };
        found.retain(|span| bonus_of(span.score) > 0.0);
        found.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(b.letters.len().cmp(&a.letters.len()))
                .then(a.text.cmp(&b.text))
        });
        found
    }

    /// 当前所有条目的得分(测试和评测用)。
    #[cfg(test)]
    fn score_for(&self, letters: &str, text: &str, now: u64) -> Option<f64> {
        let key = (crate::frontend::letters(letters), text.to_string());
        self.read().entries.get(&key).map(|e| self.score_of(e, now))
    }

    #[cfg(test)]
    fn count_for(&self, letters: &str, text: &str) -> Option<u32> {
        let key = (crate::frontend::letters(letters), text.to_string());
        self.read().entries.get(&key).map(|e| e.count)
    }

    fn trim_to_capacity(&self, now: u64) {
        let mut state = self.write();
        let mut dropped = 0usize;
        while state.entries.len() > self.settings.capacity.max(1) {
            if !evict_lowest(&mut state.entries, now, self.settings.half_life_days) {
                break;
            }
            dropped += 1;
        }
        if dropped > 0 {
            state.dirty = true;
            drop(state);
            note(&format!("词库超过容量,丢掉了 {dropped} 条得分最低的"));
        }
    }

    // -----------------------------------------------------------------------
    // 落盘
    // -----------------------------------------------------------------------

    /// 把改动写到文件(同步)。没有文件、没有改动、没拿到锁时什么也不做。成功或没事可做返回 `Ok`。
    pub fn flush(&self) -> io::Result<()> {
        self.flush_with(|path, rows| write_file(path, rows))
    }

    /// 与 [`flush`](Self::flush) 相同,写文件那一步可替换(测试用来模拟慢盘和失败)。
    /// 复制快照时才持锁,写文件时不持锁:查词不会等磁盘。
    pub(crate) fn flush_with(
        &self,
        writer: impl FnOnce(&Path, &[(Key, Entry)]) -> io::Result<()>,
    ) -> io::Result<()> {
        let Some(path) = self.path.as_ref().filter(|_| self.lock.is_some()) else {
            return Ok(());
        };
        let rows: Vec<(Key, Entry)> = {
            let mut state = self.write();
            if !state.dirty {
                return Ok(());
            }
            state.dirty = false;
            state.entries.iter().map(|(k, v)| (k.clone(), *v)).collect()
        };
        match writer(path, &rows) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.write().dirty = true;
                note(&format!("词库写文件失败({}),稍后重试", error.kind()));
                Err(error)
            }
        }
    }

    /// 启动后台落盘:有变化后等 [`FLUSH_DELAY`] 再写,期间的变化合并成一次。没有 tokio 运行时时什么也不做
    /// (退出时的 `flush`、`Drop` 仍会落盘)。
    pub fn spawn_flusher(self: &Arc<Self>) {
        if self.path.is_none() || self.lock.is_none() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let weak = Arc::downgrade(self);
        let wake = self.wake.clone();
        runtime.spawn(async move {
            loop {
                wake.notified().await;
                tokio::time::sleep(FLUSH_DELAY).await;
                let Some(lexicon) = weak.upgrade() else {
                    break;
                };
                // 写文件不在运行时线程上做。
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = lexicon.flush();
                })
                .await;
            }
        });
    }
}

impl Drop for Lexicon {
    fn drop(&mut self) {
        let _ = self.flush();
        self.wake.notify_one();
    }
}

fn score(entry: &Entry, now: u64, half_life_days: f64) -> f64 {
    let age_days = now.saturating_sub(entry.last_used) as f64 / SECS_PER_DAY;
    f64::from(entry.count) * 0.5f64.powf(age_days / half_life_days.max(f64::MIN_POSITIVE))
}

/// 淘汰得分最低的一条(同分淘汰更久没用的,再同分按键排,保证确定)。空表返回 `false`。
fn evict_lowest(entries: &mut HashMap<Key, Entry>, now: u64, half_life_days: f64) -> bool {
    let lowest = entries
        .iter()
        .min_by(|(ka, a), (kb, b)| {
            score(a, now, half_life_days)
                .total_cmp(&score(b, now, half_life_days))
                .then(a.last_used.cmp(&b.last_used))
                .then(ka.cmp(kb))
        })
        .map(|(key, _)| key.clone());
    match lowest {
        Some(key) => {
            entries.remove(&key);
            true
        }
        None => false,
    }
}

// ---------------------------------------------------------------------------
// 文件
// ---------------------------------------------------------------------------

/// 默认路径:`$XDG_DATA_HOME/pinshuo/lexicon.jsonl`,没有就 `$HOME/.local/share/pinshuo/lexicon.jsonl`。
/// 配置值:`None` 用默认,`"off"`(或空串)只用内存,其余是文件路径。
pub(crate) fn path_from_setting(setting: Option<&str>) -> Option<PathBuf> {
    match setting.map(str::trim) {
        Some("off" | "") => None,
        Some(path) => Some(PathBuf::from(path)),
        None => {
            let base = std::env::var_os("XDG_DATA_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .filter(|v| !v.is_empty())
                        .map(|home| PathBuf::from(home).join(".local/share"))
                })?;
            Some(base.join("pinshuo/lexicon.jsonl"))
        }
    }
}

fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

fn ensure_dir(path: &Path) -> io::Result<()> {
    let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) else {
        return Ok(());
    };
    if dir.exists() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

fn acquire_lock(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(lock_path(path))?;
    file.try_lock().map_err(|error| match error {
        fs::TryLockError::WouldBlock => io::Error::new(io::ErrorKind::WouldBlock, "locked"),
        fs::TryLockError::Error(error) => error,
    })?;
    Ok(file)
}

/// 读文件。不存在是 `Ok(None)`;能读但格式不对(头、行、版本、过大)是 `Err(())`(调用方改名保留)。
fn read_file(path: &Path) -> Result<Option<HashMap<Key, Entry>>, ()> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return Err(());
    }
    let text = fs::read_to_string(path).map_err(|_| ())?;
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let header: Value = serde_json::from_str(lines.next().ok_or(())?).map_err(|_| ())?;
    if header.get("v").and_then(Value::as_u64) != Some(VERSION) {
        return Err(());
    }
    let mut entries = HashMap::new();
    for line in lines {
        let row: Value = serde_json::from_str(line).map_err(|_| ())?;
        let letters = row.get("l").and_then(Value::as_str).ok_or(())?;
        let text = row.get("t").and_then(Value::as_str).ok_or(())?;
        let count = row.get("c").and_then(Value::as_u64).ok_or(())?;
        let last_used = row.get("u").and_then(Value::as_u64).ok_or(())?;
        if letters.is_empty()
            || !letters.bytes().all(|b| b.is_ascii_lowercase())
            || text.is_empty()
            || count == 0
        {
            return Err(());
        }
        entries.insert(
            (letters.to_string(), text.to_string()),
            Entry {
                count: u32::try_from(count).unwrap_or(u32::MAX),
                last_used,
            },
        );
    }
    Ok(Some(entries))
}

/// 写文件:先写同目录的临时文件(0600),再改名替换。条目按键排序,文件内容稳定。
fn write_file(path: &Path, rows: &[(Key, Entry)]) -> io::Result<()> {
    ensure_dir(path)?;
    let mut tmp_name = path.as_os_str().to_owned();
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
        let mut sorted: Vec<&(Key, Entry)> = rows.iter().collect();
        sorted.sort_by(|a, b| a.0.cmp(&b.0));
        for ((letters, text), entry) in sorted {
            writeln!(
                out,
                "{}",
                json!({ "l": letters, "t": text, "c": entry.count, "u": entry.last_used })
            )?;
        }
        out.flush()?;
        out.get_ref().sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

// ---------------------------------------------------------------------------
// 离线删除(`pinshuo-gateway --lexicon-forget` / `--lexicon-clear`)
// ---------------------------------------------------------------------------

/// 离线命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfflineAction {
    /// 删掉所有文字等于它的条目。
    Forget(String),
    /// 清空。
    Clear,
}

/// 离线命令的失败。信息里没有学到的文字。
#[derive(Debug, thiserror::Error)]
pub enum OfflineError {
    #[error("没有词库文件可用:配置写了 lexicon_path = \"off\",或找不到数据目录")]
    NoFile,
    #[error("词库文件正被 Gateway 使用,请先停掉 Gateway 再删除")]
    InUse,
    #[error("词库文件无法解析,没有动它({0})")]
    Unreadable(String),
    #[error("写词库文件失败:{0}")]
    Io(String),
}

/// 直接改文件:拿不到建议锁(Gateway 在用)就拒绝。文件不存在算 0 条。返回 `(删除的条数, 剩余的条数)`。
pub fn run_offline(setting: Option<&str>, action: &OfflineAction) -> Result<(usize, usize), OfflineError> {
    let path = path_from_setting(setting).ok_or(OfflineError::NoFile)?;
    run_offline_at(&path, action)
}

pub(crate) fn run_offline_at(path: &Path, action: &OfflineAction) -> Result<(usize, usize), OfflineError> {
    if !path.exists() {
        return Ok((0, 0));
    }
    let _lock = acquire_lock(path).map_err(|error| match error.kind() {
        io::ErrorKind::WouldBlock => OfflineError::InUse,
        kind => OfflineError::Io(format!("{kind}")),
    })?;
    let mut entries = match read_file(path) {
        Ok(Some(entries)) => entries,
        Ok(None) => return Ok((0, 0)),
        Err(()) => return Err(OfflineError::Unreadable("格式不对".to_string())),
    };
    let before = entries.len();
    match action {
        OfflineAction::Forget(text) => entries.retain(|(_, t), _| t != text),
        OfflineAction::Clear => entries.clear(),
    }
    let removed = before - entries.len();
    if removed > 0 {
        let rows: Vec<(Key, Entry)> = entries.iter().map(|(k, v)| (k.clone(), *v)).collect();
        write_file(path, &rows).map_err(|error| OfflineError::Io(format!("{}", error.kind())))?;
    }
    Ok((removed, entries.len()))
}

// ---------------------------------------------------------------------------
// 日志
// ---------------------------------------------------------------------------

/// 词库的日志出口。**只写数量和状态**:这里不接收条目,调用方也不得把文字或字母拼进来。
/// 测试里改成收集到线程本地的缓冲,用来断言日志里没有学到的内容。
fn note(message: &str) {
    #[cfg(test)]
    {
        if capture::push(message) {
            return;
        }
    }
    eprintln!("个人词库:{message}");
}

#[cfg(test)]
mod capture {
    use std::cell::RefCell;

    thread_local! {
        static LINES: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    }

    /// 开始收集本线程的日志。
    pub fn start() {
        LINES.with(|lines| *lines.borrow_mut() = Some(Vec::new()));
    }

    /// 取走收集到的日志并停止收集。
    pub fn take() -> Vec<String> {
        LINES.with(|lines| lines.borrow_mut().take().unwrap_or_default())
    }

    /// 收集中就记下并返回 `true`。
    pub fn push(message: &str) -> bool {
        LINES.with(|lines| match lines.borrow_mut().as_mut() {
            Some(buffer) => {
                buffer.push(message.to_string());
                true
            }
            None => false,
        })
    }
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;

    const DAY: u64 = 86_400;
    const T0: u64 = 1_800_000_000;

    fn settings() -> Settings {
        Settings {
            capacity: 100,
            half_life_days: 30.0,
            max_chars: 8,
            first_threshold: 5.0,
            inject: InjectMode::Full,
            inject_limit: DEFAULT_INJECT_LIMIT,
            self_learning_factor: 0.0,
            correct: true,
        }
    }

    fn learn(lex: &Lexicon, letters: &str, text: &str, now: u64) -> Option<Receipt> {
        lex.consider_at(letters, text, false, now, Instant::now())
    }

    #[test]
    fn no_entry_without_learning() {
        let lex = Lexicon::in_memory(settings());
        assert_eq!(lex.len(), 0);
        assert!(lex.matches_at("pinshuo", T0).is_empty());
    }

    #[test]
    fn first_selection_records_without_bonus() {
        let lex = Lexicon::in_memory(settings());
        assert!(learn(&lex, "pinshuo", "拼说", T0).is_some());
        assert_eq!(lex.count_for("pinshuo", "拼说"), Some(1));
        // 记录了,但第一次选词不起作用:视图里没有它。
        assert!(lex.matches_at("pinshuo", T0).is_empty());
        learn(&lex, "pinshuo", "拼说", T0 + 1);
        assert_eq!(lex.matches_at("pinshuo", T0 + 1).len(), 1);
    }

    #[test]
    fn gates_reject_each_excluded_case() {
        let lex = Lexicon::in_memory(settings());
        // 会话标了不学。
        assert!(lex.consider_at("pinshuo", "拼说", true, T0, Instant::now()).is_none());
        // 纯 ASCII、单字、回显、含 ü 的回显、超长、字母为空。
        assert!(learn(&lex, "pinshuo", "pinshuo", T0).is_none());
        assert!(learn(&lex, "ni", "ni", T0).is_none());
        assert!(learn(&lex, "ni", "你", T0).is_none());
        assert!(learn(&lex, "nv", "nü", T0).is_none());
        assert!(learn(&lex, "pinshuoshurufa", "这是一个超过最大长度限制的词语", T0).is_none());
        assert!(learn(&lex, "", "拼说", T0).is_none());
        assert!(learn(&lex, "'", "拼说", T0).is_none());
        assert_eq!(lex.len(), 0, "被拒绝的一条都不能进词库");
        // 刚好是最大长度的可以。
        assert!(learn(&lex, "abcdefgh", "一二三四五六七八", T0).is_some());
        assert_eq!(lex.len(), 1);
    }

    #[test]
    fn apostrophes_and_case_share_one_entry() {
        let lex = Lexicon::in_memory(settings());
        learn(&lex, "xi'an", "西安", T0);
        learn(&lex, "xian", "西安", T0 + 1);
        learn(&lex, "XI'AN", "西安", T0 + 2);
        assert_eq!(lex.len(), 1);
        assert_eq!(lex.count_for("xian", "西安"), Some(3));
    }

    #[test]
    fn each_piecewise_selection_is_its_own_entry() {
        let lex = Lexicon::in_memory(settings());
        learn(&lex, "pinshuo", "拼说", T0);
        learn(&lex, "shurufa", "输入法", T0 + 1);
        assert_eq!(lex.len(), 2);
        assert_eq!(lex.count_for("pinshuo", "拼说"), Some(1));
        assert_eq!(lex.count_for("shurufa", "输入法"), Some(1));
        assert_eq!(lex.count_for("pinshuoshurufa", "拼说输入法"), None);
    }

    #[test]
    fn score_halves_over_the_half_life() {
        let lex = Lexicon::in_memory(settings());
        learn(&lex, "pinshuo", "拼说", T0);
        learn(&lex, "pinshuo", "拼说", T0);
        learn(&lex, "pinshuo", "拼说", T0);
        let fresh = lex.score_for("pinshuo", "拼说", T0).unwrap();
        let aged = lex.score_for("pinshuo", "拼说", T0 + 30 * DAY).unwrap();
        assert!((fresh - 3.0).abs() < 1e-9);
        assert!((aged - 1.5).abs() < 1e-9, "一个半衰期后得分减半,实际 {aged}");
        // 未来的时间(时钟回拨)不衰减。
        assert!((lex.score_for("pinshuo", "拼说", T0 - DAY).unwrap() - 3.0).abs() < 1e-9);
    }

    #[test]
    fn count_grows_and_last_used_updates() {
        let lex = Lexicon::in_memory(settings());
        learn(&lex, "pinshuo", "拼说", T0);
        learn(&lex, "pinshuo", "拼说", T0 + 100);
        assert_eq!(lex.count_for("pinshuo", "拼说"), Some(2));
        let key = ("pinshuo".to_string(), "拼说".to_string());
        assert_eq!(lex.read().entries[&key].last_used, T0 + 100);
    }

    #[test]
    fn eviction_removes_the_lowest_score_first() {
        let mut s = settings();
        s.capacity = 3;
        let lex = Lexicon::in_memory(s);
        // 常用的两条,和一条很久以前的。
        learn(&lex, "aa", "甲甲", T0);
        learn(&lex, "aa", "甲甲", T0);
        learn(&lex, "aa", "甲甲", T0);
        learn(&lex, "bb", "乙乙", T0);
        learn(&lex, "bb", "乙乙", T0);
        learn(&lex, "cc", "丙丙", T0 - 120 * DAY);
        assert_eq!(lex.len(), 3);
        // 满了,再来一条新的:过时的那条被淘汰,常用的都在。
        learn(&lex, "dd", "丁丁", T0);
        assert_eq!(lex.len(), 3);
        assert_eq!(lex.count_for("cc", "丙丙"), None);
        assert!(lex.count_for("aa", "甲甲").is_some());
        assert!(lex.count_for("bb", "乙乙").is_some());
        assert!(lex.count_for("dd", "丁丁").is_some());
    }

    #[test]
    fn rollback_removes_a_new_entry() {
        let lex = Lexicon::in_memory(settings());
        let receipt = learn(&lex, "pinshuo", "拼说", T0).unwrap();
        assert!(lex.rollback(&receipt));
        assert_eq!(lex.len(), 0);
    }

    #[test]
    fn rollback_decrements_a_repeated_entry() {
        let lex = Lexicon::in_memory(settings());
        learn(&lex, "pinshuo", "拼说", T0);
        let receipt = learn(&lex, "pinshuo", "拼说", T0 + 50).unwrap();
        assert_eq!(lex.count_for("pinshuo", "拼说"), Some(2));
        assert!(lex.rollback(&receipt));
        assert_eq!(lex.count_for("pinshuo", "拼说"), Some(1));
        let key = ("pinshuo".to_string(), "拼说".to_string());
        assert_eq!(lex.read().entries[&key].last_used, T0, "上次使用时间也回到写入之前");
        // 回执只能用一次。
        assert!(!lex.rollback(&receipt));
        assert_eq!(lex.count_for("pinshuo", "拼说"), Some(1));
    }

    #[test]
    fn rollback_refused_after_a_newer_write() {
        let lex = Lexicon::in_memory(settings());
        let first = learn(&lex, "pinshuo", "拼说", T0).unwrap();
        let second = learn(&lex, "shurufa", "输入法", T0 + 1).unwrap();
        assert!(!lex.rollback(&first), "更新的写入之后,旧的不能撤销");
        assert_eq!(lex.len(), 2);
        assert!(lex.rollback(&second));
        assert_eq!(lex.len(), 1);
    }

    #[test]
    fn rollback_refused_after_the_window() {
        let lex = Lexicon::in_memory(settings());
        let receipt = learn(&lex, "pinshuo", "拼说", T0).unwrap();
        let late = receipt.at + ROLLBACK_WINDOW + Duration::from_millis(1);
        assert!(!lex.rollback_at(&receipt, late));
        assert_eq!(lex.len(), 1);
        // 窗口内最后一刻还可以。
        let edge = receipt.at + ROLLBACK_WINDOW;
        assert!(lex.rollback_at(&receipt, edge));
    }

    #[test]
    fn forget_removes_one_entry() {
        let lex = Lexicon::in_memory(settings());
        learn(&lex, "pinshuo", "拼说", T0);
        learn(&lex, "pinshuo", "拼说", T0);
        learn(&lex, "pinshu", "拼说", T0);
        learn(&lex, "shurufa", "输入法", T0);
        assert_eq!(lex.forget("拼说"), 2, "同一个文字的所有读音都删");
        assert_eq!(lex.len(), 1);
        assert!(lex.count_for("shurufa", "输入法").is_some());
        assert_eq!(lex.forget("不存在"), 0);
    }

    #[test]
    fn clear_removes_all_entries() {
        let lex = Lexicon::in_memory(settings());
        learn(&lex, "pinshuo", "拼说", T0);
        learn(&lex, "shurufa", "输入法", T0);
        assert_eq!(lex.clear(), 2);
        assert_eq!(lex.len(), 0);
    }

    #[test]
    fn view_matches_prefix_entries_with_count_two_or_more() {
        let lex = Lexicon::in_memory(settings());
        for _ in 0..2 {
            learn(&lex, "pinshuo", "拼说", T0);
        }
        for _ in 0..3 {
            learn(&lex, "pinshuoshurufa", "拼说输入法", T0);
        }
        learn(&lex, "shurufa", "输入法", T0);
        learn(&lex, "shurufa", "输入法", T0);
        // 预编辑 pinshuoshurufa:两个条目的字母是它的前缀,shurufa 不是。
        let found = lex.matches_at("pinshuoshurufa", T0);
        let texts: Vec<&str> = found.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["拼说输入法", "拼说"], "得分从高到低");
        assert_eq!(found[0].consumed, 14);
        assert_eq!(found[1].consumed, 7);
        // 预编辑更短时,更长的条目不匹配。
        assert_eq!(lex.matches_at("pinshuo", T0).len(), 1);
    }

    #[test]
    fn count_one_gives_no_view_entry() {
        let lex = Lexicon::in_memory(settings());
        learn(&lex, "pinshuo", "拼说", T0);
        assert!(lex.matches_at("pinshuo", T0).is_empty());
    }

    #[test]
    fn view_ignores_apostrophes() {
        let lex = Lexicon::in_memory(settings());
        learn(&lex, "xian", "西安", T0);
        learn(&lex, "xian", "西安", T0);
        assert_eq!(lex.matches_at("xi'an", T0).len(), 1);
        assert_eq!(lex.matches_at("XI'AN'ge", T0).len(), 1);
    }

    #[test]
    fn bonus_follows_the_formula_and_the_weak_signal_floor() {
        assert_eq!(bonus_of(1.0), 0.0, "score 1 的加分 0.1 低于最小加分");
        assert!((bonus_of(2.0) - 0.2).abs() < 1e-9, "score 2 正好是最小加分");
        assert!((bonus_of(5.0) - 0.5).abs() < 1e-9);
        assert_eq!(bonus_of(50.0), 1.0, "上限 1.0");
        assert_eq!(bonus_of(1.99), 0.0);
    }

    // --- 持久化 ---

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn restart_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pinshuo/lexicon.jsonl");
        {
            let lex = Lexicon::open(settings(), Some(path.clone()));
            learn(&lex, "pinshuo", "拼说", T0);
            learn(&lex, "pinshuo", "拼说", T0 + 5);
            learn(&lex, "shurufa", "输入法", T0);
            lex.flush().unwrap();
        }
        let lex = Lexicon::open(settings(), Some(path));
        assert_eq!(lex.len(), 2);
        assert_eq!(lex.count_for("pinshuo", "拼说"), Some(2));
        assert_eq!(lex.count_for("shurufa", "输入法"), Some(1));
    }

    #[test]
    fn decay_continues_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lexicon.jsonl");
        {
            let lex = Lexicon::open(settings(), Some(path.clone()));
            learn(&lex, "pinshuo", "拼说", T0);
            learn(&lex, "pinshuo", "拼说", T0);
            lex.flush().unwrap();
        }
        let lex = Lexicon::open(settings(), Some(path));
        // 重启后得分仍按上次使用的时间衰减,不是从重启时重新算。
        let score = lex.score_for("pinshuo", "拼说", T0 + 60 * DAY).unwrap();
        assert!((score - 0.5).abs() < 1e-9, "2 × 0.5^2 = 0.5,实际 {score}");
    }

    #[test]
    #[cfg(unix)]
    fn file_and_directory_are_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data/pinshuo/lexicon.jsonl");
        let lex = Lexicon::open(settings(), Some(path.clone()));
        learn(&lex, "pinshuo", "拼说", T0);
        lex.flush().unwrap();
        assert_eq!(mode_of(&path), 0o600);
        assert_eq!(mode_of(path.parent().unwrap()), 0o700);
        assert_eq!(mode_of(&lock_path(&path)), 0o600);
    }

    #[test]
    fn corrupt_file_is_kept_as_bak() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lexicon.jsonl");
        fs::write(&path, "这不是词库\n{ 坏的").unwrap();
        let lex = Lexicon::open(settings(), Some(path.clone()));
        assert_eq!(lex.len(), 0, "损坏的文件从空词库开始");
        let bak = backup_path(&path);
        assert_eq!(fs::read_to_string(&bak).unwrap(), "这不是词库\n{ 坏的", ".bak 里是原来的内容");
        assert!(!path.exists(), "没有覆盖,也没有留下新文件,直到有改动");
        // 之后照常写。
        learn(&lex, "pinshuo", "拼说", T0);
        lex.flush().unwrap();
        assert!(path.exists());
        assert_eq!(fs::read_to_string(&bak).unwrap(), "这不是词库\n{ 坏的");
    }

    #[test]
    fn a_newer_version_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lexicon.jsonl");
        fs::write(&path, "{\"v\":99}\n").unwrap();
        let lex = Lexicon::open(settings(), Some(path.clone()));
        assert_eq!(lex.len(), 0);
        assert!(backup_path(&path).exists());
    }

    #[test]
    fn flush_does_not_block_a_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lexicon.jsonl");
        let lex = Lexicon::open(settings(), Some(path));
        learn(&lex, "pinshuo", "拼说", T0);
        learn(&lex, "pinshuo", "拼说", T0);
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let slow = {
            let lex = lex.clone();
            thread::spawn(move || {
                lex.flush_with(|_, _| {
                    started_tx.send(()).unwrap();
                    // 慢盘:等测试放行才"写完"。
                    release_rx.recv().unwrap();
                    Ok(())
                })
            })
        };
        started_rx.recv().unwrap();
        // 落盘正卡在 I/O 上:查词和写入都不能被它挡住。
        let found = lex.matches_at("pinshuo", T0);
        assert_eq!(found.len(), 1);
        assert!(learn(&lex, "shurufa", "输入法", T0).is_some());
        release_tx.send(()).unwrap();
        slow.join().unwrap().unwrap();
    }

    #[test]
    fn a_failing_flush_is_only_a_status() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lexicon.jsonl");
        let lex = Lexicon::open(settings(), Some(path.clone()));
        learn(&lex, "pinshuo", "拼说", T0);
        capture::start();
        let result = lex.flush_with(|_, _| Err(io::Error::new(io::ErrorKind::PermissionDenied, "盘满了")));
        let lines = capture::take();
        assert!(result.is_err());
        assert!(lines.iter().any(|l| l.contains("写文件失败")), "失败要有一行状态");
        // 失败之后仍是脏的,下一次会重试并写成功。
        lex.flush().unwrap();
        assert!(path.exists());
        assert_eq!(lex.len(), 1);
    }

    #[test]
    fn a_second_holder_gets_memory_only_and_never_touches_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lexicon.jsonl");
        let first = Lexicon::open(settings(), Some(path.clone()));
        learn(&first, "pinshuo", "拼说", T0);
        first.flush().unwrap();
        let before = fs::read_to_string(&path).unwrap();
        let second = Lexicon::open(settings(), Some(path.clone()));
        learn(&second, "shurufa", "输入法", T0);
        second.flush().unwrap();
        drop(second);
        assert_eq!(fs::read_to_string(&path).unwrap(), before, "没拿到锁的不写文件");
    }

    // --- 离线命令 ---

    #[test]
    fn offline_forget_and_clear_edit_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lexicon.jsonl");
        {
            let lex = Lexicon::open(settings(), Some(path.clone()));
            learn(&lex, "pinshuo", "拼说", T0);
            learn(&lex, "shurufa", "输入法", T0);
            lex.flush().unwrap();
        }
        let (removed, left) = run_offline_at(&path, &OfflineAction::Forget("拼说".into())).unwrap();
        assert_eq!((removed, left), (1, 1));
        let reopened = Lexicon::open(settings(), Some(path.clone()));
        assert_eq!(reopened.len(), 1);
        assert!(reopened.count_for("shurufa", "输入法").is_some());
        drop(reopened);
        let (removed, left) = run_offline_at(&path, &OfflineAction::Clear).unwrap();
        assert_eq!((removed, left), (1, 0));
        assert_eq!(Lexicon::open(settings(), Some(path)).len(), 0);
    }

    /// 命令行 `pinshuo lexicon`(库 `pinshuo-config`)和 Gateway 各有一份读写代码;这个测试保证它们互相读得懂、
    /// 都认同一把锁。Gateway 的 `VERSION`、行规则或锁文件名变了,这里会先失败。
    #[test]
    fn files_and_lock_agree_with_the_cli_library() {
        use pinshuo_config::lexicon::{Added, Lexicon as Cli};
        use pinshuo_config::ConfigError;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lexicon.jsonl");
        let cli = Cli::new(&path);
        // 命令行写的,Gateway 读得到,而且 count >= 2 的马上参与排名。
        cli.add("pin'shuo", "拼说", 5, T0).unwrap();
        cli.add("shurufa", "输入法", 1, T0).unwrap();
        let lex = Lexicon::open(settings(), Some(path.clone()));
        assert_eq!(lex.len(), 2);
        assert_eq!(lex.count_for("pinshuo", "拼说"), Some(5));
        assert_eq!(lex.count_for("shurufa", "输入法"), Some(1));
        assert_eq!(lex.matches_at("pinshuo", T0).len(), 1);
        // Gateway 开着的时候命令行拒绝写,但能读。
        assert!(matches!(
            cli.add("ceshi", "测试", 5, T0),
            Err(ConfigError::InUse(_))
        ));
        assert_eq!(cli.list().unwrap().len(), 2);
        // Gateway 学到的、写回文件的,命令行读得到。
        learn(&lex, "ceshi", "测试", T0);
        lex.flush().unwrap();
        assert_eq!(cli.list().unwrap().len(), 3);
        drop(lex);
        // Gateway 退出后命令行可以改,Gateway 再启动读到的是改后的。
        assert!(matches!(
            cli.add("pinshuo", "拼说", 9, T0 + 1).unwrap(),
            Added::Updated { count: 5, .. }
        ));
        assert_eq!(cli.remove("测试", None).unwrap(), 1);
        let lex = Lexicon::open(settings(), Some(path));
        assert_eq!(lex.len(), 2);
        assert_eq!(lex.count_for("pinshuo", "拼说"), Some(9));
    }

    #[test]
    fn offline_refuses_while_the_lock_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lexicon.jsonl");
        let lex = Lexicon::open(settings(), Some(path.clone()));
        learn(&lex, "pinshuo", "拼说", T0);
        lex.flush().unwrap();
        let error = run_offline_at(&path, &OfflineAction::Clear).unwrap_err();
        assert!(matches!(error, OfflineError::InUse), "{error}");
        assert_eq!(lex.len(), 1);
        // 错误信息里没有学到的文字。
        assert!(!error.to_string().contains("拼说"));
        drop(lex);
        assert!(run_offline_at(&path, &OfflineAction::Clear).is_ok());
    }

    #[test]
    fn offline_on_a_missing_or_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("none.jsonl");
        assert_eq!(run_offline_at(&missing, &OfflineAction::Clear).unwrap(), (0, 0));
        let bad = dir.path().join("bad.jsonl");
        fs::write(&bad, "坏的").unwrap();
        assert!(matches!(
            run_offline_at(&bad, &OfflineAction::Clear),
            Err(OfflineError::Unreadable(_))
        ));
        assert_eq!(fs::read_to_string(&bad).unwrap(), "坏的", "不动损坏的文件");
    }

    #[test]
    fn path_setting_forms() {
        assert_eq!(path_from_setting(Some("off")), None);
        assert_eq!(path_from_setting(Some("  ")), None);
        assert_eq!(path_from_setting(Some("/x/y.jsonl")), Some(PathBuf::from("/x/y.jsonl")));
    }

    // --- 隐私 ---

    /// 学习、回滚、删除、淘汰、写失败之后,收集到的日志里没有学到的文字,也没有为它打的字母。
    fn exercise_everything_and_collect_logs(extra: impl FnOnce(&Lexicon)) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lexicon.jsonl");
        let mut s = settings();
        s.capacity = 2;
        capture::start();
        let lex = Lexicon::open(s, Some(path));
        let first = learn(&lex, "qwzxkj", "独特甲乙", T0).unwrap();
        lex.rollback(&first);
        learn(&lex, "qwzxkj", "独特甲乙", T0);
        learn(&lex, "mnbvcx", "奇异丙丁", T0);
        learn(&lex, "plokij", "稀有戊己", T0); // 满了:淘汰
        learn(&lex, "uhygtf", "罕见庚辛", T0); // 再淘汰
        lex.forget("罕见庚辛");
        let _ = lex.flush_with(|_, _| Err(io::Error::other("盘满了")));
        extra(&lex);
        lex.clear();
        drop(lex);
        capture::take()
    }

    #[test]
    fn logs_never_contain_learned_text_or_letters() {
        let lines = exercise_everything_and_collect_logs(|_| {});
        assert!(!lines.is_empty(), "这条测试要真的收到日志,否则它什么也没检查");
        let secrets = [
            "独特甲乙", "奇异丙丁", "稀有戊己", "罕见庚辛", "qwzxkj", "mnbvcx", "plokij", "uhygtf",
        ];
        for line in &lines {
            for secret in secrets {
                assert!(!line.contains(secret), "日志里出现了学到的内容:{line}");
            }
        }
        // 淘汰、删除、清空、写失败都要有(只有数量)。
        for needle in ["淘汰", "删除", "清空", "写文件失败"] {
            assert!(lines.iter().any(|l| l.contains(needle)), "缺少一行含 {needle} 的状态");
        }
    }

    /// 变异检验:往日志里加一行打印条目的代码,上面那条测试必须失败。这里直接模拟那一行。
    #[test]
    fn the_log_test_catches_a_line_that_prints_an_entry() {
        let lines = exercise_everything_and_collect_logs(|_| note("学到了 独特甲乙"));
        let leaked = lines.iter().any(|l| l.contains("独特甲乙"));
        assert!(leaked, "模拟的泄漏行必须被收集到,说明断言看得见它");
    }
}
