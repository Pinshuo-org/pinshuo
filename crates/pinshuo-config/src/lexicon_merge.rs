//! Pure merge of the personal pinyin lexicon between devices (ADR 0061, phase 1).
//!
//! This module has no I/O, no RPC and no dependency beyond this crate. It does not read or write `lexicon.jsonl`, and it does
//! not change that file's format (version 1). Phase 2 stores the state in a sidecar file and calls these functions; this module
//! only defines what "merge" means.
//!
//! # Model
//!
//! Each key `(letters, text)` has:
//!
//! - **Slots, one per device.** A slot is `(count, at)`: the device's count for the word and the time of its last write.
//!   Slots merge per device by the pair `(at, count)` taken as the larger one. For one device that only learns, `at` and
//!   `count` both grow, so this is the same as a per-device maximum of the count.
//! - **`last_used`**, the maximum over the slots and the rows merged so far.
//! - **A tombstone**, `deleted_at`, set by `forget` and by capacity eviction. A slot counts only if `at > deleted_at`.
//!   So a later learn revives a row, and an older learn does not. A slot written before the deletion is dead for good.
//!
//! The join of two states is per key: the larger `deleted_at`, the per-device maximum of slots, the larger `last_used`.
//! That join is commutative, associative and idempotent, and so is [`merge`] when capacity eviction does not fire.
//!
//! # Effective count: the maximum over live slots, not the sum
//!
//! `effective count = max(count over live slots)`. The score is `effective × 0.5^(days since last_used / half-life)`, the same
//! formula as the Gateway's `score()`. The choice is justified as follows.
//!
//! - **The daily import would be counted twice under a sum.** Every machine that runs `pinshuo lexicon import` (the daily
//!   job) writes count 3. Two machines give 3 + 3 = 6, which passes the first-place threshold of 5.0 (ADR 0037 item 8).
//!   A `max` gives 3, which is the single-machine value.
//! - **A local file cannot say which of its counts came from an import.** `lexicon.jsonl` has one count per row. When sync is
//!   first switched on, the rows an earlier import wrote are indistinguishable from learned counts. A sum would count every
//!   imported word twice on the next daily run, and every imported word would reach 6. A `max` is idempotent: the same import
//!   on the same row changes nothing.
//! - **Each learn stores `effective + 1`, not `own + 1`.** A device learns on top of the best count it knows, so after a
//!   sync a learn on the second machine is visible at once (3 → 4 on the other machine, not "1 on this machine, still 3
//!   overall"). Learns on two machines made before they sync collapse into one. That undercounts, and it never overpromotes.
//!   Single-machine behaviour is exact: an import of 3 then a learn gives 4, the same as today's CLI and Gateway.
//!
//! The first-place threshold (5.0) is therefore reached only by evidence seen on one machine. The cost is that a word chosen
//! two times on each of two machines before they sync is still worth 2, not 4. This is the safer side of the trade-off, and
//! the research note records it as the owner's default.
//!
//! # Local rows (`lexicon.jsonl`, no device)
//!
//! A row of the local view has one count and no device. It maps to the slot of a device id that the caller supplies
//! ([`admit_local`]). That id must be unique to the machine and stable (phase 2 creates it once and keeps it in the sidecar).
//! Two machines that share an id would overwrite each other's slot, so the merge could lower a count; unique ids avoid that.
//! Its `at` is the row's `last_used`.
//!
//! # Imports
//!
//! [`State::apply_import`] writes the shared slot [`IMPORT_DEVICE`], and only raises a row to [`IMPORT_COUNT`] when its
//! effective count is below that. This mirrors the CLI's import rule (an existing count of 3 or more is left alone).
//! Because the import slot is shared, the same import on many machines counts once. An import never revives a deleted
//! row (an import is not a learn; a user who deleted a word must add it back by hand). An import of a word on a device
//! that has not yet seen the deletion can still revive it. That is the same as any learn on such a device.
//!
//! # Admission and clamping
//!
//! Every incoming row is checked alone ([`admit`]). A bad row is rejected with a [`Reason`] and its index. It never rejects
//! the other rows, and a report never includes its text or letters. The rules are the Gateway's upsert and read rules:
//!
//! - letters are a non-empty run of lowercase `a`–`z` (the read rule; the upsert rule normalizes, but a synced row must
//!   already be in canonical form);
//! - text passes [`check_text`] (at least two characters, not all ASCII, no whitespace or control characters);
//! - every slot has a device id of 1 to 64 characters from `[A-Za-z0-9_-]` and a count above 0; a row with no slot and no
//!   tombstone is rejected.
//!
//! Counts above [`MAX_COUNT`] are clamped to it, and times above `now` are clamped to `now` (a future `last_used` would
//! otherwise stop the score from decaying). Clamping is not rejection; [`Admitted::clamped`] counts it.
//!
//! # Capacity
//!
//! [`merge_all`] applies capacity to the joined state, after the join. It keeps the `capacity` highest-scoring live rows and
//! tombstones the rest at `now`. Ties break on `last_used`, then on the key, so the result depends only on the inputs and
//! `now`. A tombstone from eviction stops the evicted row from coming back through a peer, because the peer's slots are no
//! newer than `now`. Because eviction is applied after the join, `merge(merge(a, b), c)` can differ from
//! `merge_all(&[a, b, c])` when capacity fires. A full exchange should use `merge_all` over every state.
//!
//! # Privacy
//!
//! No type in this module prints its text or letters with `Debug`: [`State`], [`LiveRow`], [`LocalRow`] and [`RawRow`] show
//! only counts. [`Reason`] and [`Rejection`] carry no user data.
//!
//! Tombstones are never removed in phase 1. Dead slots are removed, which changes no live view. Garbage collection of
//! tombstones is a phase 2 decision.

use std::collections::BTreeMap;
use std::fmt;

use crate::lexicon::{check_text, ImportItem, IMPORT_COUNT};

/// Largest count a synced slot may carry. A larger count is clamped and reported (see [`Admitted::clamped`]).
/// It is far above what learning produces (one per explicit selection) and far below `u32::MAX`.
pub const MAX_COUNT: u32 = 100_000;
/// The shared device slot for the daily job's imports. Every machine writes the same slot, so an import counts once.
pub const IMPORT_DEVICE: &str = "import";
/// Longest accepted device id.
pub const MAX_DEVICE_LEN: usize = 64;
/// Default half-life in days (the Gateway's default).
pub const DEFAULT_HALF_LIFE_DAYS: f64 = 30.0;
/// Default capacity (the Gateway's default).
pub const DEFAULT_CAPACITY: usize = 5000;

const SECS_PER_DAY: f64 = 86_400.0;

/// Parameters of a merge: the score's half-life and the number of live rows to keep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Policy {
    pub half_life_days: f64,
    pub capacity: usize,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            half_life_days: DEFAULT_HALF_LIFE_DAYS,
            capacity: DEFAULT_CAPACITY,
        }
    }
}

/// Why a row was rejected. The variants carry no user data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Letters are empty or not lowercase `a`–`z`.
    Letters,
    /// Text fails the lexicon's text rules.
    Text,
    /// A slot has a count of 0.
    Count,
    /// A device id is empty, too long, or has characters outside `[A-Za-z0-9_-]`.
    Device,
    /// The row has no slot and no tombstone.
    Empty,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Reason::Letters => "letters must be non-empty lowercase a-z",
            Reason::Text => "text must be at least two characters, not all ASCII, with no whitespace or control characters",
            Reason::Count => "count must be greater than 0",
            Reason::Device => "device id must be 1 to 64 characters from A-Z, a-z, 0-9, '-' and '_'",
            Reason::Empty => "row has no count and no tombstone",
        })
    }
}

/// A rejected input row: its position in the input and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rejection {
    pub index: usize,
    pub reason: Reason,
}

type Key = (String, String);

/// One device's count for a key and the time of its last write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Slot {
    /// Ordered first, so the join takes the later write, and on a tie the larger count.
    at: u64,
    count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    slots: BTreeMap<String, Slot>,
    last_used: u64,
    deleted_at: Option<u64>,
}

impl Record {
    fn empty() -> Self {
        Self {
            slots: BTreeMap::new(),
            last_used: 0,
            deleted_at: None,
        }
    }

    fn live_slots(&self) -> impl Iterator<Item = &Slot> {
        let deleted_at = self.deleted_at;
        self.slots
            .values()
            .filter(move |s| deleted_at.is_none_or(|d| s.at > d))
    }

    /// The largest count among the live slots, or `None` if the row is deleted.
    fn effective(&self) -> Option<u32> {
        self.live_slots().map(|s| s.count).max()
    }

    fn is_live(&self) -> bool {
        self.effective().is_some()
    }

    fn newest_write(&self) -> u64 {
        self.slots.values().map(|s| s.at).max().unwrap_or(0)
    }

    /// Drops slots at or before the tombstone. They can never count again, so the live view does not change.
    fn prune(&mut self) {
        if let Some(d) = self.deleted_at {
            self.slots.retain(|_, s| s.at > d);
        }
    }

    fn join(&mut self, other: &Record) {
        self.deleted_at = match (self.deleted_at, other.deleted_at) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.last_used = self.last_used.max(other.last_used);
        for (device, slot) in &other.slots {
            self.slots
                .entry(device.clone())
                .and_modify(|mine| *mine = (*mine).max(*slot))
                .or_insert(*slot);
        }
    }
}

/// Redacted: shows only the number of rows.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct State {
    rows: BTreeMap<Key, Record>,
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "State {{ rows: {} }}", self.rows.len())
    }
}

/// One row the lexicon would show: a live key with its effective count and score. Redacted under `Debug`.
#[derive(Clone, PartialEq)]
pub struct LiveRow {
    pub letters: String,
    pub text: String,
    /// The largest live count (see the module docs).
    pub count: u32,
    pub last_used: u64,
    /// `count × 0.5^(days since last_used / half-life)`, as the Gateway computes it.
    pub score: f64,
}

impl fmt::Debug for LiveRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "LiveRow {{ count: {}, last_used: {}, score: {:.3}, .. }}",
            self.count, self.last_used, self.score
        )
    }
}

/// One raw slot as it arrives from a file or a peer. It is checked by [`admit`].
#[derive(Clone, PartialEq, Eq)]
pub struct RawSlot {
    pub device: String,
    pub count: u64,
    pub at: u64,
}

impl fmt::Debug for RawSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RawSlot {{ count: {}, at: {} }}", self.count, self.at)
    }
}

/// One raw row as it arrives from a file or a peer. Redacted under `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct RawRow {
    pub letters: String,
    pub text: String,
    pub slots: Vec<RawSlot>,
    pub last_used: u64,
    pub deleted_at: Option<u64>,
}

impl fmt::Debug for RawRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "RawRow {{ slots: {}, last_used: {}, deleted: {}, .. }}",
            self.slots.len(),
            self.last_used,
            self.deleted_at.is_some()
        )
    }
}

/// One row of the local view (`lexicon.jsonl`): a single count and no device. Redacted under `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct LocalRow {
    pub letters: String,
    pub text: String,
    pub count: u64,
    pub last_used: u64,
}

impl fmt::Debug for LocalRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "LocalRow {{ count: {}, last_used: {}, .. }}",
            self.count, self.last_used
        )
    }
}

/// Result of checking input rows: the admitted state, the rejected rows, and how many values were clamped.
#[derive(Debug, Clone, PartialEq)]
pub struct Admitted {
    pub state: State,
    pub rejected: Vec<Rejection>,
    /// Counts clamped to [`MAX_COUNT`] (one per slot).
    pub clamped: usize,
}

/// Result of an import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOutcome {
    /// Rows raised to [`IMPORT_COUNT`].
    pub raised: usize,
    /// Rows already at or above [`IMPORT_COUNT`] (no change).
    pub unchanged: usize,
    /// Rows that are deleted, which an import does not revive.
    pub skipped_deleted: usize,
    /// Items that fail the admission rules.
    pub rejected: Vec<Rejection>,
}

/// Report of a capacity eviction (returned by [`State::evict`]). Only a count, never the rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Evicted(pub usize);

/// The score of a row at `now`, as the Gateway computes it.
pub fn score(count: u32, last_used: u64, now: u64, half_life_days: f64) -> f64 {
    let age_days = now.saturating_sub(last_used) as f64 / SECS_PER_DAY;
    f64::from(count) * 0.5f64.powf(age_days / half_life_days.max(f64::MIN_POSITIVE))
}

fn check_key(letters: &str, text: &str) -> Result<(), Reason> {
    if letters.is_empty() || !letters.bytes().all(|b| b.is_ascii_lowercase()) {
        return Err(Reason::Letters);
    }
    check_text(text).map_err(|_| Reason::Text)
}

fn check_device(device: &str) -> Result<(), Reason> {
    let ok = !device.is_empty()
        && device.len() <= MAX_DEVICE_LEN
        && device
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(Reason::Device)
    }
}

impl State {
    /// Number of rows that are alive now or deleted (tombstoned). Not the number a learner sees: see [`State::live`].
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Live rows, sorted by (letters, text), with the effective count and score at `now`.
    pub fn live(&self, now: u64, half_life_days: f64) -> Vec<LiveRow> {
        self.rows
            .iter()
            .filter_map(|((letters, text), rec)| {
                let count = rec.effective()?;
                Some(LiveRow {
                    letters: letters.clone(),
                    text: text.clone(),
                    count,
                    last_used: rec.last_used,
                    score: score(count, rec.last_used, now, half_life_days),
                })
            })
            .collect()
    }

    /// The effective count of a key, or `None` if it is absent or deleted.
    pub fn effective_count(&self, letters: &str, text: &str) -> Option<u32> {
        self.rows
            .get(&(letters.to_string(), text.to_string()))
            .and_then(Record::effective)
    }

    /// Records one explicit selection on `device`. The new count is the effective count plus one (capped at
    /// [`MAX_COUNT`]), and the write time is at least `now`, at least the device's previous write, and after the tombstone if
    /// there is one. So a learn after a deletion revives the row, and it starts from the live counts only.
    /// The letters must already be canonical (lowercase `a`–`z`); the Gateway's normalization happens before this call.
    pub fn learn(
        &mut self,
        device: &str,
        letters: &str,
        text: &str,
        now: u64,
    ) -> Result<u32, Reason> {
        check_device(device)?;
        check_key(letters, text)?;
        let rec = self
            .rows
            .entry((letters.to_string(), text.to_string()))
            .or_insert_with(Record::empty);
        let count = rec
            .effective()
            .unwrap_or(0)
            .saturating_add(1)
            .min(MAX_COUNT);
        let floor = rec.deleted_at.map_or(0, |d| d + 1);
        let previous = rec.slots.get(device).map_or(0, |s| s.at);
        let at = now.max(floor).max(previous);
        rec.slots.insert(device.to_string(), Slot { at, count });
        rec.last_used = rec.last_used.max(at);
        rec.prune();
        Ok(count)
    }

    /// Deletes a live row by tombstoning it: every slot written so far becomes dead. Returns `false` (and changes nothing) if
    /// the row is absent or already deleted.
    pub fn forget(&mut self, letters: &str, text: &str, now: u64) -> bool {
        let Some(rec) = self.rows.get_mut(&(letters.to_string(), text.to_string())) else {
            return false;
        };
        if !rec.is_live() {
            return false;
        }
        let top = rec.newest_write().max(now);
        rec.deleted_at = Some(rec.deleted_at.map_or(top, |d| d.max(top)));
        rec.prune();
        true
    }

    /// Applies a batch import (the daily job). A row below [`IMPORT_COUNT`] is raised to it, with a write time of `now`, in the
    /// shared [`IMPORT_DEVICE`] slot. A row at or above it, or deleted, is left alone. Each item is checked alone.
    pub fn apply_import(&mut self, items: &[ImportItem], now: u64) -> ImportOutcome {
        let mut outcome = ImportOutcome {
            raised: 0,
            unchanged: 0,
            skipped_deleted: 0,
            rejected: Vec::new(),
        };
        for (index, item) in items.iter().enumerate() {
            if let Err(reason) = check_key(&item.letters, &item.text) {
                outcome.rejected.push(Rejection { index, reason });
                continue;
            }
            let key = (item.letters.clone(), item.text.clone());
            match self.rows.get_mut(&key) {
                Some(rec) if !rec.is_live() => outcome.skipped_deleted += 1,
                Some(rec) if rec.effective().unwrap_or(0) >= IMPORT_COUNT => outcome.unchanged += 1,
                Some(rec) => {
                    let at = now.max(rec.deleted_at.map_or(0, |d| d + 1));
                    rec.slots.insert(
                        IMPORT_DEVICE.to_string(),
                        Slot {
                            at,
                            count: IMPORT_COUNT,
                        },
                    );
                    rec.last_used = rec.last_used.max(at);
                    outcome.raised += 1;
                }
                None => {
                    let mut rec = Record::empty();
                    rec.slots.insert(
                        IMPORT_DEVICE.to_string(),
                        Slot {
                            at: now,
                            count: IMPORT_COUNT,
                        },
                    );
                    rec.last_used = now;
                    self.rows.insert(key, rec);
                    outcome.raised += 1;
                }
            }
        }
        outcome
    }

    /// Joins one admitted row into the state.
    fn join_row(&mut self, key: Key, record: Record) {
        match self.rows.get_mut(&key) {
            Some(mine) => mine.join(&record),
            None => {
                self.rows.insert(key, record);
            }
        }
    }

    /// Joins another state into this one (no eviction, no pruning).
    fn join_state(&mut self, other: &State) {
        for (key, record) in &other.rows {
            self.join_row(key.clone(), record.clone());
        }
    }

    fn prune_all(&mut self) {
        for rec in self.rows.values_mut() {
            rec.prune();
        }
    }

    /// Keeps the `capacity` highest-scoring live rows, tombstoning the rest at `now`. Returns how many were evicted.
    pub fn evict(&mut self, now: u64, policy: &Policy) -> Evicted {
        let capacity = policy.capacity.max(1);
        let mut ranked: Vec<(f64, u64, Key)> = self
            .rows
            .iter()
            .filter_map(|(key, rec)| {
                let count = rec.effective()?;
                Some((
                    score(count, rec.last_used, now, policy.half_life_days),
                    rec.last_used,
                    key.clone(),
                ))
            })
            .collect();
        if ranked.len() <= capacity {
            return Evicted(0);
        }
        ranked.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let victims: Vec<Key> = ranked
            .drain(..ranked.len() - capacity)
            .map(|(_, _, k)| k)
            .collect();
        for key in &victims {
            if let Some(rec) = self.rows.get_mut(key) {
                let top = rec.newest_write().max(now);
                rec.deleted_at = Some(rec.deleted_at.map_or(top, |d| d.max(top)));
                rec.prune();
            }
        }
        Evicted(victims.len())
    }
}

/// Checks input rows one by one. A bad row is rejected alone; the others are admitted. Times above `now` are clamped to
/// `now`, and counts above [`MAX_COUNT`] are clamped to it.
pub fn admit(rows: &[RawRow], now: u64) -> Admitted {
    let mut state = State::default();
    let mut rejected = Vec::new();
    let mut clamped = 0;
    for (index, row) in rows.iter().enumerate() {
        match admit_row(row, now) {
            Ok((key, record, n)) => {
                clamped += n;
                state.join_row(key, record);
            }
            Err(reason) => rejected.push(Rejection { index, reason }),
        }
    }
    state.prune_all();
    Admitted {
        state,
        rejected,
        clamped,
    }
}

fn admit_row(row: &RawRow, now: u64) -> Result<(Key, Record, usize), Reason> {
    check_key(&row.letters, &row.text)?;
    if row.slots.is_empty() && row.deleted_at.is_none() {
        return Err(Reason::Empty);
    }
    let mut record = Record {
        slots: BTreeMap::new(),
        last_used: row.last_used.min(now),
        deleted_at: row.deleted_at.map(|d| d.min(now)),
    };
    let mut clamped = 0;
    for raw in &row.slots {
        check_device(&raw.device)?;
        if raw.count == 0 {
            return Err(Reason::Count);
        }
        let count = if raw.count > u64::from(MAX_COUNT) {
            clamped += 1;
            MAX_COUNT
        } else {
            // Within MAX_COUNT, so the conversion cannot fail.
            u32::try_from(raw.count).unwrap_or(MAX_COUNT)
        };
        let slot = Slot {
            at: raw.at.min(now),
            count,
        };
        record
            .slots
            .entry(raw.device.clone())
            .and_modify(|mine| *mine = (*mine).max(slot))
            .or_insert(slot);
    }
    record.last_used = record.last_used.max(record.newest_write());
    record.prune();
    Ok(((row.letters.clone(), row.text.clone()), record, clamped))
}

/// Checks the rows of the local view and gives each one the slot of `device` (see the module docs). Each row's `last_used` is
/// its write time.
pub fn admit_local(device: &str, rows: &[LocalRow], now: u64) -> Admitted {
    let raw: Vec<RawRow> = rows
        .iter()
        .map(|r| RawRow {
            letters: r.letters.clone(),
            text: r.text.clone(),
            slots: vec![RawSlot {
                device: device.to_string(),
                count: r.count,
                at: r.last_used,
            }],
            last_used: r.last_used,
            deleted_at: None,
        })
        .collect();
    admit(&raw, now)
}

/// Joins any number of states and applies capacity once, at the end. Use this for a full exchange: every device merges
/// the same set with the same `now` and gets the same result, whatever the order.
pub fn merge_all(states: &[&State], now: u64, policy: &Policy) -> State {
    let mut joined = State::default();
    for state in states {
        joined.join_state(state);
    }
    joined.prune_all();
    joined.evict(now, policy);
    joined.prune_all();
    joined
}

/// Merges two states (see [`merge_all`]). Commutative; idempotent when no eviction fires.
pub fn merge(a: &State, b: &State, now: u64, policy: &Policy) -> State {
    merge_all(&[a, b], now, policy)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;
    const DAY: u64 = 86_400;

    /// Synthetic words only.
    const KEYS: [(&str, &str); 6] = [
        ("pinshuo", "拼说"),
        ("ceshi", "测试"),
        ("zhongwen", "中文输入"),
        ("shuru", "输入法"),
        ("xiaoxi", "消息"),
        ("moxing", "模型"),
    ];

    /// Seeded PRNG (splitmix64). No dependency.
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next_u64() % n
        }
    }

    fn policy() -> Policy {
        Policy {
            half_life_days: 30.0,
            capacity: 1_000_000,
        }
    }

    fn item(key: (&str, &str)) -> ImportItem {
        ImportItem {
            letters: key.0.to_string(),
            text: key.1.to_string(),
        }
    }

    /// A state built from random learns, imports and (optionally) forgets on one device, at times within the last few hours
    /// before `NOW`.
    fn random_ops(rng: &mut Rng, device: &str, ops: usize, forgets: bool) -> State {
        let mut state = State::default();
        for _ in 0..ops {
            let key = KEYS[rng.below(KEYS.len() as u64) as usize];
            let at = NOW - rng.below(20_000);
            match rng.below(12) {
                0 if forgets => {
                    state.forget(key.0, key.1, at);
                }
                1 => {
                    state.apply_import(&[item(key)], at);
                }
                _ => {
                    state.learn(device, key.0, key.1, at).unwrap();
                }
            }
        }
        state
    }

    fn random_state(rng: &mut Rng, device: &str, ops: usize) -> State {
        random_ops(rng, device, ops, true)
    }

    fn raw(letters: &str, text: &str, device: &str, count: u64, at: u64) -> RawRow {
        RawRow {
            letters: letters.into(),
            text: text.into(),
            slots: vec![RawSlot {
                device: device.into(),
                count,
                at,
            }],
            last_used: at,
            deleted_at: None,
        }
    }

    fn count_of(state: &State, key: (&str, &str)) -> Option<u32> {
        state.effective_count(key.0, key.1)
    }

    #[test]
    fn merge_is_commutative() {
        let mut rng = Rng(1);
        let p = policy();
        for _ in 0..200 {
            let a = random_state(&mut rng, "dev-a", 30);
            let b = random_state(&mut rng, "dev-b", 30);
            assert_eq!(merge(&a, &b, NOW, &p), merge(&b, &a, NOW, &p));
        }
    }

    #[test]
    fn merge_is_associative_without_eviction() {
        let mut rng = Rng(2);
        let p = policy();
        for _ in 0..200 {
            let a = random_state(&mut rng, "dev-a", 25);
            let b = random_state(&mut rng, "dev-b", 25);
            let c = random_state(&mut rng, "dev-c", 25);
            let left = merge(&merge(&a, &b, NOW, &p), &c, NOW, &p);
            let right = merge(&a, &merge(&b, &c, NOW, &p), NOW, &p);
            assert_eq!(left, right);
            assert_eq!(left, merge_all(&[&a, &b, &c], NOW, &p));
        }
    }

    #[test]
    fn merge_is_idempotent() {
        let mut rng = Rng(3);
        let p = policy();
        for _ in 0..200 {
            let a = random_state(&mut rng, "dev-a", 40);
            assert_eq!(merge(&a, &a, NOW, &p), a);
        }
        // With eviction: a second merge of an already-evicted state changes nothing.
        let small = Policy {
            half_life_days: 30.0,
            capacity: 2,
        };
        let a = random_state(&mut rng, "dev-a", 40);
        let once = merge(&a, &a, NOW, &small);
        assert_eq!(merge(&once, &once, NOW, &small), once);
    }

    #[test]
    fn three_devices_converge_whatever_the_order() {
        let mut rng = Rng(4);
        let p = policy();
        for round in 0..50 {
            let mut devices = [
                random_state(&mut rng, "dev-a", 30),
                random_state(&mut rng, "dev-b", 30),
                random_state(&mut rng, "dev-c", 30),
            ];
            // Full exchange in each of the six orders: every device merges the three states.
            let orders = [
                [0, 1, 2],
                [0, 2, 1],
                [1, 0, 2],
                [1, 2, 0],
                [2, 0, 1],
                [2, 1, 0],
            ];
            let mut results = Vec::new();
            for order in orders {
                let set = [&devices[order[0]], &devices[order[1]], &devices[order[2]]];
                results.push(merge_all(&set, NOW, &p));
            }
            assert!(results.windows(2).all(|w| w[0] == w[1]), "round {round}");

            // Pairwise gossip in a fixed but interleaved order converges to the same state.
            for _ in 0..3 {
                for (i, j) in [(0, 1), (1, 2), (2, 0)] {
                    let merged = merge(&devices[i], &devices[j], NOW, &p);
                    devices[i] = merged.clone();
                    devices[j] = merged;
                }
            }
            assert_eq!(devices[0], devices[1]);
            assert_eq!(devices[1], devices[2]);
            assert_eq!(devices[0], results[0]);
        }
    }

    #[test]
    fn forget_wins_over_an_older_learn_and_a_newer_learn_revives() {
        let p = policy();
        let key = KEYS[0];
        let mut a = State::default();
        a.learn("dev-a", key.0, key.1, NOW - 100).unwrap();
        a.learn("dev-a", key.0, key.1, NOW - 90).unwrap();
        assert_eq!(count_of(&a, key), Some(2));

        // Device B deletes the row at NOW - 50.
        let mut b = merge(&State::default(), &a, NOW, &p);
        assert!(b.forget(key.0, key.1, NOW - 50));
        let deleted = merge(&a, &b, NOW, &p);
        assert_eq!(count_of(&deleted, key), None);

        // Device C learned the word at NOW - 60, before the deletion. It must not revive the row.
        let mut c = State::default();
        c.learn("dev-c", key.0, key.1, NOW - 60).unwrap();
        let after_c = merge(&deleted, &c, NOW, &p);
        assert_eq!(count_of(&after_c, key), None);

        // A learn at NOW - 10, after the deletion, revives the row, and starts from the live counts (none): count 1.
        let mut d = State::default();
        d.learn("dev-d", key.0, key.1, NOW - 10).unwrap();
        let revived = merge(&after_c, &d, NOW, &p);
        assert_eq!(count_of(&revived, key), Some(1));
    }

    #[test]
    fn deleted_rows_stay_deleted_after_exchange() {
        let mut rng = Rng(5);
        let p = policy();
        let key = KEYS[1];
        // Random history first (all before NOW); then every device learns the key after it, and device a deletes it.
        let mut devices = [
            random_state(&mut rng, "dev-a", 20),
            random_state(&mut rng, "dev-b", 20),
            random_state(&mut rng, "dev-c", 20),
        ];
        for (i, d) in devices.iter_mut().enumerate() {
            d.learn(["dev-a", "dev-b", "dev-c"][i], key.0, key.1, NOW + 1)
                .unwrap();
        }
        let synced = merge_all(&[&devices[0], &devices[1], &devices[2]], NOW + 2, &p);
        devices[0] = synced.clone();
        devices[1] = synced.clone();
        devices[2] = synced;
        assert!(devices[0].effective_count(key.0, key.1).is_some());
        assert!(devices[0].forget(key.0, key.1, NOW + 5));

        // Full exchange, with device b still holding the pre-deletion copy.
        for _ in 0..2 {
            for (i, j) in [(0, 1), (1, 2), (2, 0)] {
                let merged = merge(&devices[i], &devices[j], NOW + 10, &p);
                devices[i] = merged.clone();
                devices[j] = merged;
            }
        }
        for d in &devices {
            assert_eq!(count_of(d, key), None);
            assert!(d
                .live(NOW + 10, 30.0)
                .iter()
                .all(|row| (row.letters.as_str(), row.text.as_str()) != key));
        }
    }

    #[test]
    fn counts_never_fall_except_by_forget() {
        let mut rng = Rng(6);
        let p = policy();
        for _ in 0..200 {
            // No forgets here: a forget is the one allowed way for a count to disappear.
            let a = random_ops(&mut rng, "dev-a", 30, false);
            let b = random_ops(&mut rng, "dev-b", 30, false);
            let merged = merge(&a, &b, NOW, &p);
            for key in KEYS {
                let before = [count_of(&a, key), count_of(&b, key)];
                let after = count_of(&merged, key);
                for old in before.into_iter().flatten() {
                    // A live count in an input is still live in the merge (no forget here), and not lower.
                    assert!(
                        after.is_some_and(|n| n >= old),
                        "key {key:?}: {old} -> {after:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn merged_rows_pass_the_admission_rules() {
        let mut rng = Rng(7);
        let p = policy();
        for _ in 0..100 {
            let a = random_state(&mut rng, "dev-a", 40);
            let b = random_state(&mut rng, "dev-b", 40);
            let merged = merge(&a, &b, NOW, &p);
            for row in merged.live(NOW, 30.0) {
                assert!(check_key(&row.letters, &row.text).is_ok(), "{row:?}");
                assert!((1..=MAX_COUNT).contains(&row.count));
                assert!(row.last_used <= NOW);
                assert!(row.score.is_finite() && row.score > 0.0);
            }
        }
    }

    #[test]
    fn one_bad_row_does_not_reject_the_others() {
        let good_a = raw("pinshuo", "拼说", "dev-a", 3, NOW - DAY);
        let good_b = raw("ceshi", "测试", "dev-a", 4, NOW - DAY);
        let rows = vec![
            good_a.clone(),
            raw("Pinshuo", "拼说", "dev-a", 3, NOW), // uppercase letters
            raw("ceshi", "test", "dev-a", 3, NOW),   // all ASCII text
            raw("moxing", "模型", "dev a", 3, NOW),  // device id with a space
            raw("moxing", "模型", "dev-a", 0, NOW),  // count 0
            RawRow {
                letters: "moxing".into(),
                text: "模型".into(),
                slots: vec![],
                last_used: NOW,
                deleted_at: None,
            }, // no slot, no tombstone
            good_b.clone(),
            raw("xiaoxi", "消 息", "dev-a", 3, NOW), // whitespace in text
        ];
        let admitted = admit(&rows, NOW);
        let rejected: Vec<(usize, Reason)> = admitted
            .rejected
            .iter()
            .map(|r| (r.index, r.reason))
            .collect();
        assert_eq!(
            rejected,
            vec![
                (1, Reason::Letters),
                (2, Reason::Text),
                (3, Reason::Device),
                (4, Reason::Count),
                (5, Reason::Empty),
                (7, Reason::Text),
            ]
        );
        assert_eq!(count_of(&admitted.state, KEYS[0]), Some(3));
        assert_eq!(count_of(&admitted.state, KEYS[1]), Some(4));
        assert_eq!(admitted.state.len(), 2);
    }

    #[test]
    fn out_of_range_values_are_clamped_and_reported() {
        let rows = vec![
            raw("pinshuo", "拼说", "dev-a", u64::MAX, NOW + 10 * DAY),
            raw("ceshi", "测试", "dev-a", 2, NOW - DAY),
        ];
        let admitted = admit(&rows, NOW);
        assert!(admitted.rejected.is_empty());
        assert_eq!(admitted.clamped, 1);
        assert_eq!(count_of(&admitted.state, KEYS[0]), Some(MAX_COUNT));
        let live = admitted.state.live(NOW, 30.0);
        let clamped_row = live.iter().find(|r| r.letters == "pinshuo").unwrap();
        // The future time is clamped to now, so the score does not grow above the count.
        assert_eq!(clamped_row.last_used, NOW);
        assert!(clamped_row.score <= f64::from(MAX_COUNT));
    }

    #[test]
    fn capacity_eviction_is_deterministic_and_evicted_rows_do_not_come_back() {
        let mut rng = Rng(8);
        let mut full = State::default();
        for i in 0..12u64 {
            let letters = format!("w{}", (b'a' + i as u8) as char);
            // Distinct, valid words: letters a-z, text with two Chinese characters.
            let text = format!("词{}", char::from_u32(0x4E00 + i as u32).unwrap());
            let device = if i % 2 == 0 { "dev-a" } else { "dev-b" };
            for _ in 0..=(rng.below(4)) {
                full.learn(device, &letters, &text, NOW - (i * 3_600))
                    .unwrap();
            }
        }
        let small = Policy {
            half_life_days: 30.0,
            capacity: 4,
        };
        let first = merge_all(&[&full], NOW, &small);
        let second = merge_all(&[&full], NOW, &small);
        assert_eq!(first, second);
        assert_eq!(first.live(NOW, 30.0).len(), 4);

        // A peer still holds every row, all written before `NOW`. It must not bring the evicted rows back.
        let merged_with_peer = merge(&first, &full, NOW, &small);
        assert_eq!(merged_with_peer.live(NOW, 30.0).len(), 4);
        let kept: Vec<String> = first
            .live(NOW, 30.0)
            .into_iter()
            .map(|r| r.letters)
            .collect();
        let kept_after: Vec<String> = merged_with_peer
            .live(NOW, 30.0)
            .into_iter()
            .map(|r| r.letters)
            .collect();
        assert_eq!(kept, kept_after);
    }

    #[test]
    fn daily_import_on_two_devices_counts_once() {
        let p = policy();
        let key = KEYS[2];
        let mut a = State::default();
        let mut b = State::default();
        // Both machines run the daily import the same day, from the same file.
        assert_eq!(a.apply_import(&[item(key)], NOW).raised, 1);
        assert_eq!(b.apply_import(&[item(key)], NOW + 30).raised, 1);
        assert_eq!(count_of(&a, key), Some(IMPORT_COUNT));
        let synced = merge(&a, &b, NOW + 60, &p);
        assert_eq!(count_of(&synced, key), Some(IMPORT_COUNT), "3, not 6");
        let row = synced.live(NOW + 60, 30.0).into_iter().next().unwrap();
        assert!(
            row.score < 5.0,
            "an import alone is below the first-place threshold"
        );

        // Another daily run on either machine changes nothing.
        let mut again = synced.clone();
        let outcome = again.apply_import(&[item(key)], NOW + DAY);
        assert_eq!((outcome.raised, outcome.unchanged), (0, 1));
        assert_eq!(again, synced);
    }

    #[test]
    fn a_local_row_and_the_import_of_the_same_word_do_not_double_count() {
        // The local view already holds the row from an earlier import (count 3). Sync starts, and the daily job runs again.
        let p = policy();
        let key = KEYS[3];
        let local = admit_local(
            "machine-1",
            &[LocalRow {
                letters: key.0.into(),
                text: key.1.into(),
                count: u64::from(IMPORT_COUNT),
                last_used: NOW - DAY,
            }],
            NOW,
        );
        assert!(local.rejected.is_empty());
        let mut state = local.state;
        let outcome = state.apply_import(&[item(key)], NOW);
        assert_eq!(outcome.unchanged, 1);
        assert_eq!(count_of(&state, key), Some(IMPORT_COUNT));
        let other = State::default();
        assert_eq!(
            count_of(&merge(&state, &other, NOW, &p), key),
            Some(IMPORT_COUNT)
        );
    }

    #[test]
    fn learning_after_a_sync_builds_on_the_merged_count() {
        let p = policy();
        let key = KEYS[4];
        let mut a = State::default();
        for i in 0..3 {
            a.learn("dev-a", key.0, key.1, NOW - 100 + i).unwrap();
        }
        // Device b receives a's state, then learns once: 3 -> 4, visible on both devices.
        let mut b = merge(&a, &State::default(), NOW, &p);
        assert_eq!(b.learn("dev-b", key.0, key.1, NOW).unwrap(), 4);
        let merged = merge(&a, &b, NOW + 1, &p);
        assert_eq!(count_of(&merged, key), Some(4));
    }

    #[test]
    fn concurrent_learns_collapse_to_the_larger_count() {
        // Two devices learn the same word before they sync. The result is 1, not 2: undercounting, never overpromoting.
        let p = policy();
        let key = KEYS[5];
        let mut a = State::default();
        let mut b = State::default();
        a.learn("dev-a", key.0, key.1, NOW).unwrap();
        b.learn("dev-b", key.0, key.1, NOW).unwrap();
        assert_eq!(count_of(&merge(&a, &b, NOW, &p), key), Some(1));
    }

    #[test]
    fn an_import_does_not_revive_a_deleted_row_and_does_not_lower_a_count() {
        let key = KEYS[0];
        let mut state = State::default();
        state.learn("dev-a", key.0, key.1, NOW - 100).unwrap();
        assert!(state.forget(key.0, key.1, NOW - 50));
        let outcome = state.apply_import(&[item(key)], NOW);
        assert_eq!((outcome.skipped_deleted, outcome.raised), (1, 0));
        assert_eq!(count_of(&state, key), None);

        let other = KEYS[1];
        let mut learned = State::default();
        for i in 0..5 {
            learned
                .learn("dev-a", other.0, other.1, NOW - 200 + i)
                .unwrap();
        }
        let before = learned.clone();
        let outcome = learned.apply_import(&[item(other)], NOW);
        assert_eq!((outcome.unchanged, outcome.raised), (1, 0));
        assert_eq!(learned, before);
    }

    #[test]
    fn a_relearn_after_a_forget_starts_from_one_even_on_a_device_that_kept_the_old_count() {
        let p = policy();
        let key = KEYS[1];
        let mut a = State::default();
        for i in 0..5 {
            a.learn("dev-a", key.0, key.1, NOW - 300 + i).unwrap();
        }
        let mut b = merge(&State::default(), &a, NOW, &p);
        assert!(b.forget(key.0, key.1, NOW - 100));
        let deleted = merge(&a, &b, NOW, &p);
        // Device a relearns after the deletion arrives: it builds on the live counts (none), so 1.
        let mut a2 = deleted.clone();
        assert_eq!(a2.learn("dev-a", key.0, key.1, NOW - 10).unwrap(), 1);
        assert_eq!(count_of(&merge(&deleted, &a2, NOW, &p), key), Some(1));
    }

    #[test]
    fn logs_and_debug_never_contain_row_text_or_letters() {
        let p = policy();
        let key = KEYS[0];
        let mut state = State::default();
        state.learn("dev-a", key.0, key.1, NOW).unwrap();
        let admitted = admit(
            &[
                raw(key.0, key.1, "dev-a", 3, NOW),
                raw("Pinshuo", "拼说x", "dev a", 3, NOW),
            ],
            NOW,
        );
        let local = admit_local(
            "dev-b",
            &[LocalRow {
                letters: key.0.into(),
                text: key.1.into(),
                count: 2,
                last_used: NOW,
            }],
            NOW,
        );
        let merged = merge(&admitted.state, &local.state, NOW, &p);
        let outcome = State::default().apply_import(&[item(key), item(("Bad", "拼说"))], NOW);
        let rows = [
            raw(key.0, key.1, "dev-a", 3, NOW),
            RawRow {
                letters: key.0.into(),
                text: key.1.into(),
                slots: vec![],
                last_used: NOW,
                deleted_at: None,
            },
        ];
        let local_rows = [LocalRow {
            letters: key.0.into(),
            text: key.1.into(),
            count: 2,
            last_used: NOW,
        }];
        let mut text = String::new();
        text.push_str(&format!(
            "{state:?}\n{admitted:?}\n{local:?}\n{merged:?}\n{outcome:?}\n"
        ));
        text.push_str(&format!("{:?}\n{:?}\n", rows, local_rows));
        text.push_str(&format!("{:?}\n", merged.live(NOW, 30.0)));
        text.push_str(&format!("{:?}\n", Reason::Letters));
        for row in &admitted.rejected {
            text.push_str(&format!("{row:?} {}\n", row.reason));
        }
        for forbidden in ["pinshuo", "Pinshuo", "拼说", "Bad"] {
            assert!(
                !text.contains(forbidden),
                "output contains {forbidden:?}: {text}"
            );
        }
        assert!(text.contains("State {"));
    }
}
