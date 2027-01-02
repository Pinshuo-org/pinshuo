//! Personal pinyin lexicon (decision 0037 / ADR 0037): "which words the user explicitly picked", owned by the Gateway
//! and treated the same for every pinyin backend.
//!
//! The key is `(letters, text)`: `letters` is the normalized span of letters the candidate consumed (the same `letters()`
//! fusion uses to compare preedits), `text` is the committed text; the value is `{count, last_used}`. The score is
//! `count × 0.5^(days since last use / half-life)`.
//!
//! Boundaries:
//! - **The only write entry point is [`Lexicon::consider`].** All learning gates live there: it rejects sessions marked
//!   no-learn, pure ASCII, fewer than 2 characters, an echo of the letters, over the maximum length, and empty letters.
//!   Its only call site is the success branch after a pinyin selection is confirmed.
//! - **The first selection is only recorded and has no effect.** [`Lexicon::matches`] returns only entries with `count >= 2`.
//! - **Local only, never sent out, never logged.** Logs carry only counts and states (via [`note`]), never the learned
//!   text or the letters typed for it. File 0600, directory 0700.
//! - **Reads and writes do not wait on each other.** A lookup takes only the read lock and copies only the matching
//!   entries; flushing to disk is a background task, at most once per [`FLUSH_DELAY`], writing a temporary file and then
//!   renaming it, with no lock held during I/O.
//! - **An advisory lock sits next to the file** (`<file>.lock`). The Gateway holds it for as long as it runs; the offline
//!   delete command refuses when it cannot get the lock, and a second Gateway that cannot get it uses memory only and
//!   never overwrites the file.
//! - **A corrupt file** is renamed to `.bak` and the lexicon starts empty; nothing is overwritten.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::config::{GatewaySection, InjectMode};

/// File format version.
const VERSION: u64 = 1;
/// From which selection on an entry takes effect (ranking and injection).
pub(crate) const MIN_COUNT: u32 = 2;
/// Coefficient of the personal bonus: `bonus = min(1, BONUS_PER_SCORE × score)`. `score = 2` is exactly the minimum bonus 0.2 of ADR 0022.
const BONUS_PER_SCORE: f64 = 0.1;
/// Upper limit of the personal bonus.
const MAX_BONUS: f64 = 1.0;
/// Time window for undoing the most recent write.
pub(crate) const ROLLBACK_WINDOW: Duration = Duration::from_secs(5);
/// Coalescing interval of the background flush: after the first change, wait this long before writing; changes in between are merged into one write.
const FLUSH_DELAY: Duration = Duration::from_secs(2);
const SECS_PER_DAY: f64 = 86_400.0;
/// Maximum number of bytes read from one file; anything larger is treated as corrupt.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Lexicon parameters, from the `[gateway]` configuration.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Settings {
    pub capacity: usize,
    pub half_life_days: f64,
    pub max_chars: usize,
    pub first_threshold: f64,
    pub inject: InjectMode,
    pub inject_limit: usize,
    pub self_learning_factor: f64,
    /// In-sentence correction (decision 0044 / ADR 0044).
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

/// Maximum number of candidates injected per composition.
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
    /// There are in-memory changes not yet flushed to disk.
    dirty: bool,
    /// Incremented on every write (learn, rollback, delete, clear); a rollback only accepts the most recent one.
    seq: u64,
}

/// Result of an add or adjust through the admin API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upserted {
    /// The normalized letters.
    pub letters: String,
    /// When adjusting an existing entry, its (count, last used) before the change; `None` means newly created.
    pub previous: Option<(u32, u64)>,
}

/// Why the admin API refused to add an entry. Does not include the word itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum UpsertError {
    #[error("pinyin may only contain a-z (apostrophes and spaces allowed) and must not be empty")]
    Letters,
    #[error("text must be at least two characters, not all ASCII, and contain no whitespace or control characters")]
    Text,
    #[error("count must be greater than 0")]
    Count,
}

/// Receipt of one write: the session keeps it to undo the write within the window.
#[derive(Debug, Clone)]
pub(crate) struct Receipt {
    key: Key,
    /// The entry before the write; `None` means this write created it.
    prev: Option<Entry>,
    seq: u64,
    at: Instant,
}

/// One matching entry in the view: letters consumed, text, count, score.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Match {
    pub consumed: u32,
    pub text: String,
    pub count: u32,
    pub score: f64,
}

/// A lexicon entry usable for in-sentence correction (decision 0044 / ADR 0044).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Span {
    /// The normalized letters (lowercase, no apostrophes).
    pub letters: String,
    pub text: String,
    pub score: f64,
}

/// The personal signal of one candidate. Both `score` and `bonus` are already scaled by the self-learning backend factor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Personal {
    pub score: f64,
    /// Personal bonus; 0 for decayed entries below the minimum bonus.
    pub bonus: f64,
    /// An injected candidate (no engine source): not ordered within its group by the personal bonus; it can only replace the first item through the first-place rule.
    pub injected: bool,
}

/// The personal view used by one `fuse`: a snapshot, so `rerank` stays a pure function.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PersonalView {
    entries: HashMap<(u32, String), Personal>,
    /// A personal score must be at least this to replace the first item.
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

/// Converts a score into the personal bonus: `min(1, 0.1 × score)`; 0 for decayed entries below the minimum bonus (0.2) of ADR 0022.
pub(crate) fn bonus_of(score: f64) -> f64 {
    let bonus = (BONUS_PER_SCORE * score).min(MAX_BONUS);
    if bonus < crate::frontend::MIN_BONUS {
        0.0
    } else {
        bonus
    }
}

/// The personal lexicon.
pub(crate) struct Lexicon {
    settings: Settings,
    state: RwLock<State>,
    /// The file on disk; `None` means memory only.
    path: Option<PathBuf>,
    /// The advisory lock held. `None`: no file, or the file is held by another process (then nothing is written, so neither overwrites the other).
    lock: Option<Locked>,
    wake: Arc<tokio::sync::Notify>,
}

impl fmt::Debug for Lexicon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Only counts and state, never entries.
        f.debug_struct("Lexicon")
            .field("entries", &self.len())
            .field("persisted", &self.lock.is_some())
            .finish()
    }
}

impl Lexicon {
    /// A memory-only lexicon (`lexicon_path = "off"`, tests).
    pub fn in_memory(settings: Settings) -> Arc<Self> {
        Arc::new(Self {
            settings,
            state: RwLock::new(State::default()),
            path: None,
            lock: None,
            wake: Arc::new(tokio::sync::Notify::new()),
        })
    }

    /// Opens (creating if needed) the lexicon on a file: creates the 0700 directory, takes the advisory lock, reads the
    /// file. A corrupt file is renamed to `.bak` and the lexicon starts empty. Without the lock (another Gateway is using
    /// it) it uses memory only. No failure here keeps the Gateway from starting.
    pub fn open(settings: Settings, path: Option<PathBuf>) -> Arc<Self> {
        let Some(path) = path else {
            return Self::in_memory(settings);
        };
        if let Err(error) = ensure_dir(&path) {
            note(&format!("cannot create the lexicon directory ({}); using memory only this time", error.kind()));
            return Self::in_memory(settings);
        }
        let lock = match acquire_lock(&path) {
            Ok(lock) => Some(lock),
            Err(error) => {
                note(&format!("the lexicon file is in use or cannot be locked ({}); using memory only this time", error.kind()));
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
                        Ok(()) => note("cannot parse the lexicon file; kept it renamed as .bak and starting with an empty lexicon"),
                        Err(error) => note(&format!(
                            "cannot parse the lexicon file and renaming it also failed ({}); not writing the file this time",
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
        // The file has more entries than the capacity (the setting was lowered): keep the highest-scoring ones.
        lexicon.trim_to_capacity(unix_now());
        let count = lexicon.len();
        if count > 0 {
            note(&format!("loaded {count} entries"));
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

    /// Score: `count × 0.5^(days / half-life)`. No decay when `now` is earlier than `last_used`.
    fn score_of(&self, entry: &Entry, now: u64) -> f64 {
        score(entry, now, self.settings.half_life_days)
    }

    // -----------------------------------------------------------------------
    // Learning: the only write entry point
    // -----------------------------------------------------------------------

    /// Learns one explicit selection. `letters` is the span of letters the candidate consumed (normalized again), `text`
    /// is the committed text, `no_learn` means the session is marked no-learn. Writes only after passing every learning
    /// gate and returns the receipt of this write; returns `None` when rejected.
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
        // Do not learn a pinyin echo (including spellings with ü).
        if crate::frontend::letters(text) == letters {
            return None;
        }
        let key = (letters, text.to_string());
        let mut state = self.write();
        let prev = state.entries.get(&key).copied();
        let mut evicted = 0usize;
        if prev.is_none() {
            // When full, evict the lowest-scoring old entry first, then let the new one in.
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
            note(&format!("lexicon full; evicted the {evicted} lowest-scoring entries"));
        }
        self.wake.notify_one();
        Some(Receipt {
            key,
            prev,
            seq,
            at,
        })
    }

    /// Undoes the most recent write: a new entry is deleted, a repeated one is restored to its state before the write.
    /// Only the most recent write, and only within [`ROLLBACK_WINDOW`]. If another write happened in between (including
    /// delete and clear), the window has passed, or the entry is gone, nothing changes and it returns `false`.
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
    // Deletion
    // -----------------------------------------------------------------------

    /// Deletes every entry whose text equals `text` (whatever the letters). Returns how many were deleted.
    pub fn forget(&self, text: &str) -> usize {
        self.forget_entry(text, None)
    }

    /// Deletes entries whose text equals `text`; with `letters` (already normalized), only the one whose letters also match. Returns how many were deleted.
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
            note(&format!("removed {removed} entries"));
            self.wake.notify_one();
        }
        removed
    }

    // -----------------------------------------------------------------------
    // Admin API (decision 0041 / ADR 0041): list, add or adjust. Called only by AdminService, bypassing the learning gates
    // -----------------------------------------------------------------------

    /// Whether the lexicon has a file (and got the lock): `false` means memory only, and the content is gone once the Gateway exits.
    pub fn is_persisted(&self) -> bool {
        self.path.is_some() && self.lock.is_some()
    }

    /// All entries as `(letters, text, count, last used)`, sorted by (letters, text).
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

    /// Adds an entry, or sets the count of the same existing entry to `count`; the last-used time is set to now. Entries
    /// that fail the admission rules are refused, and the error does not include the word. The admission rules match the
    /// configuration-independent part of the learning gates: letters are pinyin letters only (apostrophes and whitespace
    /// allowed); text is at least two characters, has no whitespace or control characters, and is not pure ASCII; `count`
    /// is greater than 0. The length limit `max_chars` only restricts automatic learning and is not enforced here.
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
        // Over capacity, drop the lowest-scoring ones (the entry just added scores highest unless the capacity is already full of higher ones).
        self.trim_to_capacity(now);
        note("added or adjusted 1 entry through the admin API");
        self.wake.notify_one();
        Ok(Upserted {
            letters,
            previous: previous.map(|e| (e.count, e.last_used)),
        })
    }

    /// Clears everything. Returns how many entries were cleared.
    pub fn clear(&self) -> usize {
        let mut state = self.write();
        let removed = state.entries.len();
        state.entries.clear();
        state.seq += 1;
        state.dirty = true;
        drop(state);
        note(&format!("cleared ({removed} entries)"));
        self.wake.notify_one();
        removed
    }

    // -----------------------------------------------------------------------
    // Lookup
    // -----------------------------------------------------------------------

    /// Entries whose letters are a prefix of `preedit_letters` and with `count >= 2`, highest score first. Takes only the read lock and copies only the matches.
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

    /// For in-sentence correction: entries with `count >= 2` whose letters occur in `wanted` (but are not the whole
    /// preedit; that is injection's job) and whose score has not decayed to no bonus, highest score first. Takes only the
    /// read lock and copies only the matches.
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

    /// The current score of an entry (for tests and evaluation).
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
            note(&format!("over capacity; dropped the {dropped} lowest-scoring entries"));
        }
    }

    // -----------------------------------------------------------------------
    // Flushing to disk
    // -----------------------------------------------------------------------

    /// Writes changes to the file (synchronously). Does nothing without a file, without changes, or without the lock. Returns `Ok` on success or when there is nothing to do.
    pub fn flush(&self) -> io::Result<()> {
        self.flush_with(|path, rows| write_file(path, rows))
    }

    /// Same as [`flush`](Self::flush), with a replaceable file-writing step (tests use it to simulate a slow disk and
    /// failures). The lock is held only while copying the snapshot, not while writing the file: lookups never wait on the disk.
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
                note(&format!("failed to write the lexicon file ({}); will retry later", error.kind()));
                Err(error)
            }
        }
    }

    /// Starts the background flush: after a change, waits [`FLUSH_DELAY`] before writing, merging changes in between
    /// into one write. Does nothing without a tokio runtime (`flush` on exit and `Drop` still write to disk).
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
                // File writes do not run on a runtime thread.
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

/// Evicts the lowest-scoring entry (on a tie, the one unused for longer, then by key, so the result is deterministic). Returns `false` for an empty map.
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
// File
// ---------------------------------------------------------------------------

/// Default path: `$XDG_DATA_HOME/pinshuo/lexicon.jsonl`, otherwise `$HOME/.local/share/pinshuo/lexicon.jsonl`.
/// Setting value: `None` uses the default, `"off"` (or an empty string) means memory only, anything else is a file path.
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

/// The held advisory lock. Dropping it unlocks explicitly: closing alone keeps the lock while a child process being
/// spawned elsewhere in this program still has a copy of the descriptor (until its `exec`).
struct Locked(File);

impl Drop for Locked {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn acquire_lock(path: &Path) -> io::Result<Locked> {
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
    Ok(Locked(file))
}

/// Reads the file. Missing is `Ok(None)`; readable but malformed (header, line, version, too large) is `Err(())` (the caller keeps it renamed).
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

/// Writes the file: first a temporary file (0600) in the same directory, then a rename over the original. Entries are sorted by key so the content is stable.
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
// Offline deletion (`pinshuo-gateway --lexicon-forget` / `--lexicon-clear`)
// ---------------------------------------------------------------------------

/// An offline command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfflineAction {
    /// Delete every entry whose text equals this.
    Forget(String),
    /// Clear everything.
    Clear,
}

/// Failure of an offline command. Messages never contain learned text.
#[derive(Debug, thiserror::Error)]
pub enum OfflineError {
    #[error("no lexicon file available: the config sets lexicon_path = \"off\", or the data directory cannot be found")]
    NoFile,
    #[error("the lexicon file is in use by the Gateway; stop the Gateway before deleting")]
    InUse,
    #[error("cannot parse the lexicon file; left it untouched ({0})")]
    Unreadable(String),
    #[error("failed to write the lexicon file: {0}")]
    Io(String),
}

/// Edits the file directly: refuses without the advisory lock (the Gateway is using it). A missing file counts as 0 entries. Returns `(entries deleted, entries left)`.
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
        Err(()) => return Err(OfflineError::Unreadable("malformed".to_string())),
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
// Logging
// ---------------------------------------------------------------------------

/// The lexicon's log outlet. **Only counts and states**: it takes no entries, and callers must not splice text or letters
/// into the message. In tests it collects into a thread-local buffer, used to assert that logs contain nothing learned.
fn note(message: &str) {
    #[cfg(test)]
    {
        if capture::push(message) {
            return;
        }
    }
    eprintln!("personal lexicon: {message}");
}

#[cfg(test)]
mod capture {
    use std::cell::RefCell;

    thread_local! {
        static LINES: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    }

    /// Starts collecting this thread's logs.
    pub fn start() {
        LINES.with(|lines| *lines.borrow_mut() = Some(Vec::new()));
    }

    /// Takes the collected logs and stops collecting.
    pub fn take() -> Vec<String> {
        LINES.with(|lines| lines.borrow_mut().take().unwrap_or_default())
    }

    /// While collecting, records the message and returns `true`.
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
        // Recorded, but the first selection has no effect: it is not in the view.
        assert!(lex.matches_at("pinshuo", T0).is_empty());
        learn(&lex, "pinshuo", "拼说", T0 + 1);
        assert_eq!(lex.matches_at("pinshuo", T0 + 1).len(), 1);
    }

    #[test]
    fn gates_reject_each_excluded_case() {
        let lex = Lexicon::in_memory(settings());
        // The session is marked no-learn.
        assert!(lex.consider_at("pinshuo", "拼说", true, T0, Instant::now()).is_none());
        // Pure ASCII, single character, echo, echo with ü, too long, empty letters.
        assert!(learn(&lex, "pinshuo", "pinshuo", T0).is_none());
        assert!(learn(&lex, "ni", "ni", T0).is_none());
        assert!(learn(&lex, "ni", "你", T0).is_none());
        assert!(learn(&lex, "nv", "nü", T0).is_none());
        assert!(learn(&lex, "pinshuoshurufa", "这是一个超过最大长度限制的词语", T0).is_none());
        assert!(learn(&lex, "", "拼说", T0).is_none());
        assert!(learn(&lex, "'", "拼说", T0).is_none());
        assert_eq!(lex.len(), 0, "no rejected entry may enter the lexicon");
        // Exactly the maximum length is allowed.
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
        assert!((aged - 1.5).abs() < 1e-9, "the score halves after one half-life, got {aged}");
        // A time in the future (clock moved back) does not decay.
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
        // Two frequently used entries, and one from long ago.
        learn(&lex, "aa", "甲甲", T0);
        learn(&lex, "aa", "甲甲", T0);
        learn(&lex, "aa", "甲甲", T0);
        learn(&lex, "bb", "乙乙", T0);
        learn(&lex, "bb", "乙乙", T0);
        learn(&lex, "cc", "丙丙", T0 - 120 * DAY);
        assert_eq!(lex.len(), 3);
        // Full, then a new one arrives: the stale one is evicted and the frequent ones stay.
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
        assert_eq!(lex.read().entries[&key].last_used, T0, "the last-used time also returns to its value before the write");
        // A receipt can be used only once.
        assert!(!lex.rollback(&receipt));
        assert_eq!(lex.count_for("pinshuo", "拼说"), Some(1));
    }

    #[test]
    fn rollback_refused_after_a_newer_write() {
        let lex = Lexicon::in_memory(settings());
        let first = learn(&lex, "pinshuo", "拼说", T0).unwrap();
        let second = learn(&lex, "shurufa", "输入法", T0 + 1).unwrap();
        assert!(!lex.rollback(&first), "after a newer write, the older one cannot be undone");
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
        // The last moment inside the window still works.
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
        assert_eq!(lex.forget("拼说"), 2, "every reading of the same text is deleted");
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
        // Preedit pinshuoshurufa: the letters of two entries are prefixes of it; shurufa is not.
        let found = lex.matches_at("pinshuoshurufa", T0);
        let texts: Vec<&str> = found.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["拼说输入法", "拼说"], "highest score first");
        assert_eq!(found[0].consumed, 14);
        assert_eq!(found[1].consumed, 7);
        // With a shorter preedit, the longer entry does not match.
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
        assert_eq!(bonus_of(1.0), 0.0, "the bonus 0.1 for score 1 is below the minimum bonus");
        assert!((bonus_of(2.0) - 0.2).abs() < 1e-9, "score 2 is exactly the minimum bonus");
        assert!((bonus_of(5.0) - 0.5).abs() < 1e-9);
        assert_eq!(bonus_of(50.0), 1.0, "capped at 1.0");
        assert_eq!(bonus_of(1.99), 0.0);
    }

    // --- Persistence ---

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
        // After a restart the score still decays from the last-use time, not from the restart.
        let score = lex.score_for("pinshuo", "拼说", T0 + 60 * DAY).unwrap();
        assert!((score - 0.5).abs() < 1e-9, "2 × 0.5^2 = 0.5, got {score}");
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
        assert_eq!(lex.len(), 0, "a corrupt file starts an empty lexicon");
        let bak = backup_path(&path);
        assert_eq!(fs::read_to_string(&bak).unwrap(), "这不是词库\n{ 坏的", ".bak holds the original content");
        assert!(!path.exists(), "nothing overwritten and no new file left behind until there is a change");
        // Writes work as usual afterwards.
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
                    // Slow disk: "finishes writing" only when the test releases it.
                    release_rx.recv().unwrap();
                    Ok(())
                })
            })
        };
        started_rx.recv().unwrap();
        // The flush is stuck on I/O: neither lookups nor writes may be blocked by it.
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
        let result = lex.flush_with(|_, _| Err(io::Error::new(io::ErrorKind::PermissionDenied, "disk full")));
        let lines = capture::take();
        assert!(result.is_err());
        assert!(lines.iter().any(|l| l.contains("failed to write")), "a failure must produce a status line");
        // Still dirty after the failure; the next attempt retries and succeeds.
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
        assert_eq!(fs::read_to_string(&path).unwrap(), before, "a holder without the lock does not write the file");
    }

    // --- Offline commands ---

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

    /// The `pinshuo lexicon` command line (library `pinshuo-config`) and the Gateway each have their own read/write code;
    /// this test ensures each can read the other's files and both honor the same lock. If the Gateway's `VERSION`, line
    /// rules or lock file name change, this fails first.
    #[test]
    fn files_and_lock_agree_with_the_cli_library() {
        use pinshuo_config::lexicon::{Added, Lexicon as Cli};
        use pinshuo_config::ConfigError;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lexicon.jsonl");
        let cli = Cli::new(&path);
        // What the command line writes, the Gateway reads, and entries with count >= 2 rank right away.
        cli.add("pin'shuo", "拼说", 5, T0).unwrap();
        cli.add("shurufa", "输入法", 1, T0).unwrap();
        let lex = Lexicon::open(settings(), Some(path.clone()));
        assert_eq!(lex.len(), 2);
        assert_eq!(lex.count_for("pinshuo", "拼说"), Some(5));
        assert_eq!(lex.count_for("shurufa", "输入法"), Some(1));
        assert_eq!(lex.matches_at("pinshuo", T0).len(), 1);
        // While the Gateway is running, the command line refuses to write but can read.
        assert!(matches!(
            cli.add("ceshi", "测试", 5, T0),
            Err(ConfigError::InUse(_))
        ));
        assert_eq!(cli.list().unwrap().len(), 2);
        // What the Gateway learned and wrote back to the file, the command line can read.
        learn(&lex, "ceshi", "测试", T0);
        lex.flush().unwrap();
        assert_eq!(cli.list().unwrap().len(), 3);
        drop(lex);
        // After the Gateway exits the command line can edit, and the restarted Gateway reads the edited file.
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
    fn dropping_the_lexicon_unlocks_even_with_a_copy_of_the_descriptor_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lexicon.jsonl");
        let lex = Lexicon::open(settings(), Some(path.clone()));
        // What a child process holds between fork and exec.
        let inherited = lex.lock.as_ref().unwrap().0.try_clone().unwrap();
        drop(lex);
        assert!(acquire_lock(&path).is_ok());
        drop(inherited);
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
        // The error message contains no learned text.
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
        assert_eq!(fs::read_to_string(&bad).unwrap(), "坏的", "a corrupt file is left untouched");
    }

    #[test]
    fn path_setting_forms() {
        assert_eq!(path_from_setting(Some("off")), None);
        assert_eq!(path_from_setting(Some("  ")), None);
        assert_eq!(path_from_setting(Some("/x/y.jsonl")), Some(PathBuf::from("/x/y.jsonl")));
    }

    // --- Privacy ---

    /// After learning, rollback, deletion, eviction and a failed write, the collected logs contain neither the learned text nor the letters typed for it.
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
        learn(&lex, "plokij", "稀有戊己", T0); // full: evicts
        learn(&lex, "uhygtf", "罕见庚辛", T0); // evicts again
        lex.forget("罕见庚辛");
        let _ = lex.flush_with(|_, _| Err(io::Error::other("disk full")));
        extra(&lex);
        lex.clear();
        drop(lex);
        capture::take()
    }

    #[test]
    fn logs_never_contain_learned_text_or_letters() {
        let lines = exercise_everything_and_collect_logs(|_| {});
        assert!(!lines.is_empty(), "this test must actually receive logs, otherwise it checks nothing");
        let secrets = [
            "独特甲乙", "奇异丙丁", "稀有戊己", "罕见庚辛", "qwzxkj", "mnbvcx", "plokij", "uhygtf",
        ];
        for line in &lines {
            for secret in secrets {
                assert!(!line.contains(secret), "learned content appeared in the log: {line}");
            }
        }
        // Eviction, deletion, clearing and a failed write must all appear (counts only).
        for needle in ["evicted", "removed", "cleared", "failed to write"] {
            assert!(lines.iter().any(|l| l.contains(needle)), "missing a status line containing {needle}");
        }
    }

    /// Mutation check: if code that prints an entry is added to the log, the test above must fail. This simulates that line directly.
    #[test]
    fn the_log_test_catches_a_line_that_prints_an_entry() {
        let lines = exercise_everything_and_collect_logs(|_| note("learned 独特甲乙"));
        let leaked = lines.iter().any(|l| l.contains("独特甲乙"));
        assert!(leaked, "the simulated leaking line must be collected, showing the assertion can see it");
    }
}
