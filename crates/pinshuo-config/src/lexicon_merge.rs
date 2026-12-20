//! Pure merge of the personal pinyin lexicon between devices (ADR 0061, phases 1 and 2).
//!
//! This module has no I/O, no RPC and no dependency beyond this crate. It does not read or write `lexicon.jsonl` or the sidecar
//! `lexicon.sync.json` (that is `crate::lexicon_sync`), and it does not change the lexicon file's format (version 1). Phase 2
//! adds the origin of a write (learn or import) to the slots, the reconciliation of a device's view with its sidecar state
//! ([`reconcile_view`]), and the dry-run comparison ([`plan`]). It does not apply a merge to any file.
//!
//! # Model
//!
//! Each key `(letters, text)` has:
//!
//! - **Slots, one per (device, origin).** A slot is `(count, at)`: the count of one device's writes of one origin and the time
//!   of its last write. A learn is an explicit selection, or a row a device's view held when it was last synced. An import
//!   is the bulk import (`lexicon import`, the daily job), written to the shared device [`IMPORT_DEVICE`]. Slots merge by the
//!   pair `(at, count)` taken as the larger one.
//! - **`last_used`**, the maximum over the slots and the rows merged so far.
//! - **Deletions, one per device** (`deleted_by`): the time a device deleted the row. A deletion is recorded only so that
//!   the same device's bulk imports cannot bring the row back. Other devices' deletions are carried along and never used.
//!
//! Liveness (owner decision of 2026-12-19, sync rule):
//!
//! - **A row shows while any slot of it is held.** A merge is a union of what the devices hold. A peer's slot is live in a
//!   sync merge whatever its origin and however old it is, even if this device deleted the row after that slot was written.
//!   So a word a peer still has comes back when the peer is merged in.
//! - **A deletion drops the device's own copies** (every slot it holds, its own and those merged from peers). It does not
//!   reach other devices. So a deletion sticks only when every device that still holds the word makes it.
//! - **An import never revives a row its own device deleted** (no slot held, and `deleted_by[device]` set). A deletion made
//!   on another device does not block it. An import on a device that has not deleted the row adds it, like any other row.
//! - **A manual learn revives a deleted row.** After a deletion the device holds no copy, so the count starts from the
//!   copies it gets back: a relearn with nothing merged in gives 1.
//!
//! The join of two states is per key: the per-(device, origin) maximum of slots, the per-device maximum of deletions, and the
//! larger `last_used`. That join is commutative, associative and idempotent, and so is [`merge`] when capacity eviction does
//! not fire. [`merge_all`] applies capacity after the join, which is not associative (see "Capacity" below).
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
//! Its `at` is the row's `last_used`. A view row does not say whether its count came from an import, so it is a learn.
//!
//! # Imports
//!
//! [`State::apply_import`] writes the shared slot ([`IMPORT_DEVICE`], [`Origin::Import`]), and only raises a row to
//! [`IMPORT_COUNT`] when its effective count is below that. This mirrors the CLI's import rule (an existing count of 3 or
//! more is left alone). Because the import slot is shared, the same import on many machines counts once. A row that this
//! device deleted, and that no device holds now, is skipped. Every other row is raised like a live one.
//!
//! # Reconciling a view with its sidecar
//!
//! [`reconcile_view`] combines a device's sidecar state with the current view. A key the sidecar holds live but the view no
//! longer has was deleted on this machine (by `remove`, `clear`, the Gateway, or capacity), so it is forgotten at `now`: the
//! device's copies are dropped and its deletion is recorded. The view's rows join as this device's learn slots.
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
//! drops the copies of the rest. An evicted row leaves no deletion record, so it is not tombstoned. A peer that still holds
//! it brings it back on the next merge, and capacity drops it again, because the same rule meets the same union. Ties break on
//! `last_used`, then on the key, so the result depends only on the inputs and `now`. Because eviction is applied after the
//! join, `merge(merge(a, b), c)` can differ from `merge_all(&[a, b, c])` when capacity fires. A full exchange should use
//! `merge_all` over every state.
//!
//! # Privacy
//!
//! No type in this module prints its text or letters with `Debug`: [`State`], [`LiveRow`], [`LocalRow`] and [`RawRow`] show
//! only counts. [`Reason`] and [`Rejection`] carry no user data.
//!
//! Deletion records are never removed (phases 1 and 2). Dead slots are not kept, which changes no live view. Garbage
//! collection of deletion records is still open (ADR 0061).

use std::collections::{BTreeMap, BTreeSet, HashSet};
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
    /// The row does not have the fields of the export format, or a field has the wrong type or an unknown origin.
    Shape,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Reason::Letters => "letters must be non-empty lowercase a-z",
            Reason::Text => "text must be at least two characters, not all ASCII, with no whitespace or control characters",
            Reason::Count => "count must be greater than 0",
            Reason::Device => "device id must be 1 to 64 characters from A-Z, a-z, 0-9, '-' and '_'",
            Reason::Empty => "row has no count and no tombstone",
            Reason::Shape => "row does not have the fields of the export format",
        })
    }
}

/// A rejected input row: its position in the input and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rejection {
    pub index: usize,
    pub reason: Reason,
}

/// Where a slot's count came from (ADR 0061, owner decision of 2026-12-19). A learn is a write by one device: an explicit
/// selection, or a row of that device's view. An import is the bulk import (`lexicon import`, the daily job). An import
/// never brings back a row its own device deleted; a learn does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Origin {
    Learn,
    Import,
}

impl Origin {
    /// The name used in the export format.
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Learn => "learn",
            Origin::Import => "import",
        }
    }

    /// Parses the name used in the export format.
    pub fn parse(name: &str) -> Option<Origin> {
        match name {
            "learn" => Some(Origin::Learn),
            "import" => Some(Origin::Import),
            _ => None,
        }
    }
}

type Key = (String, String);
/// A slot is one device's writes of one origin for one key.
type SlotKey = (String, Origin);

/// One slot's count and the time of its last write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Slot {
    /// Ordered first, so the join takes the later write, and on a tie the larger count.
    at: u64,
    count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    /// The slots this state holds, one per (device, origin). The row shows while it holds any.
    slots: BTreeMap<SlotKey, Slot>,
    last_used: u64,
    /// Per device: when that device deleted the row. Only the entry of the device that owns a state blocks its imports.
    deleted_by: BTreeMap<String, u64>,
}

impl Record {
    fn empty() -> Self {
        Self {
            slots: BTreeMap::new(),
            last_used: 0,
            deleted_by: BTreeMap::new(),
        }
    }

    /// Whether the row shows: it holds at least one slot.
    fn is_live(&self) -> bool {
        !self.slots.is_empty()
    }

    /// The effective count of a row that shows: the largest slot. `None` if the row does not show.
    fn effective(&self) -> Option<u32> {
        if self.is_live() {
            self.counting_max()
        } else {
            None
        }
    }

    /// The largest slot count (`None` if the row holds no slot).
    fn counting_max(&self) -> Option<u32> {
        self.slots.values().map(|s| s.count).max()
    }

    /// Whether an import on `device` must skip this row: `device` deleted it and no copy is held.
    fn blocks_import(&self, device: &str) -> bool {
        !self.is_live() && self.deleted_by.contains_key(device)
    }

    fn newest_write(&self) -> u64 {
        self.slots.values().map(|s| s.at).max().unwrap_or(0)
    }

    /// Records a write: keeps the later of the old and the new slot (by `(at, count)`) and moves `last_used` forward.
    fn write(&mut self, key: SlotKey, slot: Slot) {
        self.slots
            .entry(key)
            .and_modify(|mine| *mine = (*mine).max(slot))
            .or_insert(slot);
        self.last_used = self.last_used.max(slot.at);
    }

    fn join(&mut self, other: &Record) {
        for (device, at) in &other.deleted_by {
            self.deleted_by
                .entry(device.clone())
                .and_modify(|mine| *mine = (*mine).max(*at))
                .or_insert(*at);
        }
        self.last_used = self.last_used.max(other.last_used);
        for (key, slot) in &other.slots {
            self.slots
                .entry(key.clone())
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
    pub origin: Origin,
    pub count: u64,
    pub at: u64,
}

impl fmt::Debug for RawSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "RawSlot {{ origin: {}, count: {}, at: {} }}",
            self.origin.as_str(),
            self.count,
            self.at
        )
    }
}

/// One raw row as it arrives from a file or a peer. Redacted under `Debug`. `deleted_at` is the owner's deletion time of the row
/// (the owner is the device whose state the rows are, see [`admit`]); `None` if the owner did not delete it.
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
    /// Rows this device deleted and no device holds, which an import does not revive.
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

    /// Whether an import on `device` skips this key: `device` deleted the row and no device holds a copy of it.
    pub fn import_blocked(&self, device: &str, letters: &str, text: &str) -> bool {
        self.rows
            .get(&(letters.to_string(), text.to_string()))
            .is_some_and(|rec| rec.blocks_import(device))
    }

    /// Records one explicit selection on `device`. The new count is one more than the largest slot the state holds (capped at
    /// [`MAX_COUNT`]), and the write time is at least `now` and at least the device's previous learn. A learn revives a deleted
    /// row. After a deletion the state holds no copy, so a relearn with nothing merged in starts at 1. The letters must already
    /// be canonical (lowercase `a`–`z`); the Gateway's normalization happens before this call.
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
            .counting_max()
            .unwrap_or(0)
            .saturating_add(1)
            .min(MAX_COUNT);
        let key = (device.to_string(), Origin::Learn);
        let previous = rec.slots.get(&key).map_or(0, |s| s.at);
        let at = now.max(previous);
        rec.write(key, Slot { at, count });
        Ok(count)
    }

    /// Deletes a row on `device`: drops every copy this state holds (its own slots and the peers' ones it has merged), and
    /// records the deletion for `device` at `now`. Other devices are not told: a peer that still holds the row brings it back
    /// on the next merge. Returns `false` (and changes nothing) if the row is absent or holds no copy, or `device` is invalid.
    pub fn forget(&mut self, device: &str, letters: &str, text: &str, now: u64) -> bool {
        if check_device(device).is_err() {
            return false;
        }
        let Some(rec) = self.rows.get_mut(&(letters.to_string(), text.to_string())) else {
            return false;
        };
        if !rec.is_live() {
            return false;
        }
        rec.slots.clear();
        let at = rec.deleted_by.get(device).map_or(now, |d| (*d).max(now));
        rec.deleted_by.insert(device.to_string(), at);
        true
    }

    /// Applies a batch import on `device` (the daily job). A live row below [`IMPORT_COUNT`] is raised to it, with a write time
    /// of `now`, in the shared import slot ([`IMPORT_DEVICE`], [`Origin::Import`]). A live row at or above it is left alone. A
    /// row that `device` deleted and that no device holds is skipped: an import never revives it. Each item is checked alone.
    pub fn apply_import(&mut self, device: &str, items: &[ImportItem], now: u64) -> ImportOutcome {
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
            let slot_key = (IMPORT_DEVICE.to_string(), Origin::Import);
            match self.rows.get_mut(&key) {
                Some(rec) if rec.blocks_import(device) => outcome.skipped_deleted += 1,
                Some(rec) if rec.effective().unwrap_or(0) >= IMPORT_COUNT => outcome.unchanged += 1,
                Some(rec) => {
                    rec.write(
                        slot_key,
                        Slot {
                            at: now,
                            count: IMPORT_COUNT,
                        },
                    );
                    outcome.raised += 1;
                }
                None => {
                    let mut rec = Record::empty();
                    rec.write(
                        slot_key,
                        Slot {
                            at: now,
                            count: IMPORT_COUNT,
                        },
                    );
                    self.rows.insert(key, rec);
                    outcome.raised += 1;
                }
            }
        }
        outcome
    }

    /// The rows of `owner`'s export: every row it holds, or that it deleted (a tombstone), in key order, with its slots and its
    /// own deletion time (`deleted_at`). Another device's deletion is left out. Rows that hold nothing of `owner`'s are left out.
    pub fn to_raw_rows(&self, owner: &str) -> Vec<RawRow> {
        self.rows
            .iter()
            .filter_map(|((letters, text), rec)| {
                let deleted_at = rec.deleted_by.get(owner).copied();
                if !rec.is_live() && deleted_at.is_none() {
                    return None;
                }
                Some(RawRow {
                    letters: letters.clone(),
                    text: text.clone(),
                    slots: rec
                        .slots
                        .iter()
                        .map(|((device, origin), slot)| RawSlot {
                            device: device.clone(),
                            origin: *origin,
                            count: u64::from(slot.count),
                            at: slot.at,
                        })
                        .collect(),
                    last_used: rec.last_used,
                    deleted_at,
                })
            })
            .collect()
    }

    /// The keys that show now, in key order.
    pub fn live_keys(&self) -> Vec<(String, String)> {
        self.rows
            .iter()
            .filter(|(_, rec)| rec.is_live())
            .map(|(key, _)| key.clone())
            .collect()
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

    /// Joins another state into this one (no eviction).
    fn join_state(&mut self, other: &State) {
        for (key, record) in &other.rows {
            self.join_row(key.clone(), record.clone());
        }
    }

    /// Keeps the `capacity` highest-scoring live rows and drops the copies of the others. Returns how many were evicted. An
    /// evicted row gets no deletion record (see the module docs).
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
                rec.slots.clear();
            }
        }
        self.rows
            .retain(|_, rec| rec.is_live() || !rec.deleted_by.is_empty());
        Evicted(victims.len())
    }
}

/// Checks input rows one by one. A bad row is rejected alone; the others are admitted. Times above `now` are clamped to
/// `now`, and counts above [`MAX_COUNT`] are clamped to it. `owner` is the device whose state the rows are: its `deleted_at`
/// values are that device's own deletions, and nothing else in the rows is attributed to it.
pub fn admit(rows: &[RawRow], owner: &str, now: u64) -> Admitted {
    let mut state = State::default();
    let mut rejected = Vec::new();
    let mut clamped = 0;
    for (index, row) in rows.iter().enumerate() {
        match admit_row(row, owner, now) {
            Ok((key, record, n)) => {
                clamped += n;
                state.join_row(key, record);
            }
            Err(reason) => rejected.push(Rejection { index, reason }),
        }
    }
    Admitted {
        state,
        rejected,
        clamped,
    }
}

fn admit_row(row: &RawRow, owner: &str, now: u64) -> Result<(Key, Record, usize), Reason> {
    check_key(&row.letters, &row.text)?;
    if row.slots.is_empty() && row.deleted_at.is_none() {
        return Err(Reason::Empty);
    }
    let mut record = Record {
        slots: BTreeMap::new(),
        last_used: row.last_used.min(now),
        deleted_by: BTreeMap::new(),
    };
    if let Some(deleted_at) = row.deleted_at {
        check_device(owner)?;
        record
            .deleted_by
            .insert(owner.to_string(), deleted_at.min(now));
    }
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
            .entry((raw.device.clone(), raw.origin))
            .and_modify(|mine| *mine = (*mine).max(slot))
            .or_insert(slot);
    }
    record.last_used = record.last_used.max(record.newest_write());
    Ok(((row.letters.clone(), row.text.clone()), record, clamped))
}

/// Checks the rows of the local view and gives each one the learn slot of `device` (see the module docs). Each row's
/// `last_used` is its write time.
pub fn admit_local(device: &str, rows: &[LocalRow], now: u64) -> Admitted {
    let raw: Vec<RawRow> = rows
        .iter()
        .map(|r| RawRow {
            letters: r.letters.clone(),
            text: r.text.clone(),
            slots: vec![RawSlot {
                device: device.to_string(),
                origin: Origin::Learn,
                count: r.count,
                at: r.last_used,
            }],
            last_used: r.last_used,
            deleted_at: None,
        })
        .collect();
    admit(&raw, device, now)
}

/// Whether a device id passes the admission rules (1 to 64 characters from `[A-Za-z0-9_-]`).
pub fn valid_device(device: &str) -> bool {
    check_device(device).is_ok()
}

/// Joins any number of states without applying capacity. Commutative, associative and idempotent.
pub fn join(states: &[&State]) -> State {
    let mut joined = State::default();
    for state in states {
        joined.join_state(state);
    }
    joined
}

/// Joins any number of states and applies capacity once, at the end. Use this for a full exchange: every device merges
/// the same set with the same `now` and gets the same live view, whatever the order.
pub fn merge_all(states: &[&State], now: u64, policy: &Policy) -> State {
    let mut joined = join(states);
    joined.evict(now, policy);
    joined
}

/// Reconciles a device's sidecar state with its current view (phase 2; see the module docs). `device` is the device's own id.
/// A key the sidecar holds live but `view` does not was deleted on this machine, so it is forgotten by `device` at `now`. The
/// view's rows then join as the device's learn slots. Rows of the view that fail admission are reported in the result and
/// left out. The sidecar is not changed; the caller decides whether to write the result.
pub fn reconcile_view(sidecar: &State, view: &[LocalRow], device: &str, now: u64) -> Admitted {
    let present: HashSet<(&str, &str)> = view
        .iter()
        .map(|r| (r.letters.as_str(), r.text.as_str()))
        .collect();
    let mut state = sidecar.clone();
    for (letters, text) in sidecar.live_keys() {
        if !present.contains(&(letters.as_str(), text.as_str())) {
            state.forget(device, &letters, &text, now);
        }
    }
    let admitted = admit_local(device, view, now);
    Admitted {
        state: join(&[&state, &admitted.state]),
        rejected: admitted.rejected,
        clamped: admitted.clamped,
    }
}

/// What a dry-run merge would change, as counts only (ADR 0061 phase 2). Nothing here names a row. A merge never removes a
/// row that a peer holds, so the only removals are capacity evictions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Plan {
    /// Rows that show after the merge and did not show before, and that this device never deleted.
    pub added: usize,
    /// Rows this device deleted that show after the merge, because a peer still holds a copy (the peer's copy comes back).
    pub added_back: usize,
    /// Rows that show both before and after, with a higher effective count after.
    pub raised: usize,
    /// Rows the capacity rule removes from the merged state.
    pub evicted: usize,
}

/// Compares `local` (the state of `device`) with the merge of `local` and `incoming`, applying capacity once at the end (as
/// [`merge_all`] does). Writes nothing. Counts only.
pub fn plan(device: &str, local: &State, incoming: &[&State], now: u64, policy: &Policy) -> Plan {
    let mut all: Vec<&State> = Vec::with_capacity(incoming.len() + 1);
    all.push(local);
    all.extend_from_slice(incoming);
    let before_capacity = join(&all);
    let mut after = before_capacity.clone();
    let evicted = after.evict(now, policy).0;
    let mut plan = Plan {
        evicted,
        ..Plan::default()
    };
    let keys: BTreeSet<&Key> = local
        .rows
        .keys()
        .chain(before_capacity.rows.keys())
        .collect();
    for key in keys {
        let was = local.rows.get(key).and_then(Record::effective);
        let now_count = after.rows.get(key).and_then(Record::effective);
        match (was, now_count) {
            (None, Some(_)) => {
                let deleted_here = local
                    .rows
                    .get(key)
                    .is_some_and(|rec| rec.deleted_by.contains_key(device));
                if deleted_here {
                    plan.added_back += 1;
                } else {
                    plan.added += 1;
                }
            }
            (Some(before), Some(later)) if later > before => plan.raised += 1,
            _ => {}
        }
    }
    plan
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
                    state.forget(device, key.0, key.1, at);
                }
                1 => {
                    state.apply_import(device, &[item(key)], at);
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
                origin: Origin::Learn,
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
    fn a_peer_row_comes_back_after_a_local_delete() {
        let p = policy();
        let key = KEYS[0];
        let mut a = State::default();
        a.learn("dev-a", key.0, key.1, NOW - 100).unwrap();
        a.learn("dev-a", key.0, key.1, NOW - 90).unwrap();
        assert_eq!(count_of(&a, key), Some(2));

        // Device b takes a copy; then device a deletes the word. a holds nothing and records its own deletion.
        let b = merge(&State::default(), &a, NOW - 80, &p);
        assert!(a.forget("dev-a", key.0, key.1, NOW - 50));
        assert_eq!(count_of(&a, key), None);

        // The sync merge brings b's copy back on a, with its count: b still holds the word, so the deletion does not stick.
        let synced = merge(&a, &b, NOW, &p);
        assert_eq!(count_of(&synced, key), Some(2));
        assert_eq!(merge(&b, &a, NOW, &p), synced);
    }

    #[test]
    fn a_deletion_sticks_only_when_every_device_that_holds_the_word_makes_it() {
        let p = policy();
        let key = KEYS[1];
        let mut a = State::default();
        a.learn("dev-a", key.0, key.1, NOW - 100).unwrap();
        let b = merge(&State::default(), &a, NOW - 90, &p);
        let c = merge(&State::default(), &a, NOW - 90, &p);

        // a deletes; b and c still hold the word, so the full exchange brings it back on every device.
        assert!(a.forget("dev-a", key.0, key.1, NOW - 50));
        let all = merge_all(&[&a, &b, &c], NOW, &p);
        assert_eq!(
            count_of(&all, key),
            Some(1),
            "a deletion on one device does not stick"
        );

        // Two of the three devices delete (each drops the copies it holds); the third still holds one, so it comes back.
        let mut two = [all.clone(), all.clone(), all.clone()];
        assert!(two[0].forget("dev-a", key.0, key.1, NOW - 40));
        assert!(two[1].forget("dev-b", key.0, key.1, NOW - 40));
        assert_eq!(
            count_of(&merge_all(&[&two[0], &two[1], &two[2]], NOW, &p), key),
            Some(1)
        );

        // The third deletes as well: nobody holds a copy, and a full exchange keeps the row gone.
        assert!(two[2].forget("dev-c", key.0, key.1, NOW - 30));
        let gone = merge_all(&[&two[0], &two[1], &two[2]], NOW, &p);
        assert_eq!(count_of(&gone, key), None);
        assert!(gone
            .live(NOW, 30.0)
            .iter()
            .all(|row| (row.letters.as_str(), row.text.as_str()) != key));
    }

    #[test]
    fn a_peers_deletion_does_not_remove_a_row_held_here() {
        let p = policy();
        let key = KEYS[4];
        let mut a = State::default();
        a.learn("dev-a", key.0, key.1, NOW - 100).unwrap();
        let mut b = merge(&State::default(), &a, NOW - 90, &p);
        assert!(b.forget("dev-b", key.0, key.1, NOW - 50));
        assert_eq!(count_of(&b, key), None);
        // a still holds the word, so merging b in keeps it on a, and on b.
        assert_eq!(count_of(&merge(&a, &b, NOW, &p), key), Some(1));
        assert_eq!(count_of(&merge(&b, &a, NOW, &p), key), Some(1));
    }

    #[test]
    fn a_stale_copy_brings_back_a_row_deleted_after_it_was_written() {
        // A copy taken before a deletion still holds the word. Merging it in is a sync of a device that still has the word.
        let p = policy();
        let key = KEYS[2];
        let mut a = State::default();
        a.learn("dev-a", key.0, key.1, NOW - 100).unwrap();
        let stale = a.clone();
        assert!(a.forget("dev-a", key.0, key.1, NOW - 50));
        assert_eq!(count_of(&merge(&a, &stale, NOW, &p), key), Some(1));
    }

    #[test]
    fn a_relearn_after_a_delete_with_no_copy_starts_from_one() {
        let p = policy();
        let key = KEYS[1];
        let mut a = State::default();
        for i in 0..5 {
            a.learn("dev-a", key.0, key.1, NOW - 300 + i).unwrap();
        }
        assert!(a.forget("dev-a", key.0, key.1, NOW - 100));
        // Nothing is merged in, so the relearn builds on no copy: 1, not 6.
        assert_eq!(a.learn("dev-a", key.0, key.1, NOW - 10).unwrap(), 1);
        assert_eq!(
            count_of(&merge(&a, &State::default(), NOW, &p), key),
            Some(1)
        );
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
        let admitted = admit(&rows, "dev-a", NOW);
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
        let admitted = admit(&rows, "dev-a", NOW);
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
        assert_eq!(a.apply_import("dev-a", &[item(key)], NOW).raised, 1);
        assert_eq!(b.apply_import("dev-b", &[item(key)], NOW + 30).raised, 1);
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
        let outcome = again.apply_import("dev-a", &[item(key)], NOW + DAY);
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
        let outcome = state.apply_import("machine-1", &[item(key)], NOW);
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
        assert!(state.forget("dev-a", key.0, key.1, NOW - 50));
        let outcome = state.apply_import("dev-a", &[item(key)], NOW);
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
        let outcome = learned.apply_import("dev-a", &[item(other)], NOW);
        assert_eq!((outcome.unchanged, outcome.raised), (1, 0));
        assert_eq!(learned, before);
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
            "dev-a",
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
        let outcome =
            State::default().apply_import("dev-a", &[item(key), item(("Bad", "拼说"))], NOW);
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

    #[test]
    fn import_after_a_delete_on_the_same_device_does_not_revive() {
        let p = policy();
        let key = KEYS[0];
        let mut state = State::default();
        state.learn("dev-a", key.0, key.1, NOW - 100).unwrap();
        assert!(state.forget("dev-a", key.0, key.1, NOW - 50));
        let outcome = state.apply_import("dev-a", &[item(key)], NOW);
        assert_eq!((outcome.skipped_deleted, outcome.raised), (1, 0));
        assert_eq!(count_of(&state, key), None);
        assert_eq!(
            count_of(&merge(&state, &State::default(), NOW, &p), key),
            None
        );
    }

    #[test]
    fn an_import_on_a_peer_that_has_not_seen_the_delete_brings_the_row_back() {
        let p = policy();
        let key = KEYS[1];
        let mut a = State::default();
        a.learn("dev-a", key.0, key.1, NOW - 100).unwrap();
        // Device b has seen the learn but not the deletion.
        let mut b = merge(&State::default(), &a, NOW - 90, &p);
        assert!(a.forget("dev-a", key.0, key.1, NOW - 50));
        // b runs the daily import after the deletion. b deleted nothing, so the import is not blocked there: it raises to 3.
        assert_eq!(b.apply_import("dev-b", &[item(key)], NOW - 40).raised, 1);
        assert_eq!(count_of(&b, key), Some(IMPORT_COUNT));
        // A peer's live copy is added back on a, whatever its origin.
        let synced = merge(&a, &b, NOW, &p);
        assert_eq!(count_of(&synced, key), Some(IMPORT_COUNT));
        assert_eq!(merge(&b, &a, NOW, &p), synced);
    }

    #[test]
    fn a_peers_deletion_does_not_block_my_import() {
        let key = KEYS[3];
        let mut a = State::default();
        a.learn("dev-a", key.0, key.1, NOW - 100).unwrap();
        assert!(a.forget("dev-a", key.0, key.1, NOW - 50));
        // The export of a carries a's deletion. Read as a's own (owner dev-a), it is a's tombstone and no one else's.
        let raws = a.to_raw_rows("dev-a");
        assert_eq!(raws.len(), 1);
        assert_eq!(raws[0].deleted_at, Some(NOW - 50));
        let read = admit(&raws, "dev-a", NOW);
        assert!(read.rejected.is_empty());
        // b has deleted nothing, so its import adds the word.
        let mut b = read.state.clone();
        let outcome = b.apply_import("dev-b", &[item(key)], NOW);
        assert_eq!((outcome.raised, outcome.skipped_deleted), (1, 0));
        // a's own import is still blocked.
        let mut own = read.state.clone();
        let outcome = own.apply_import("dev-a", &[item(key)], NOW);
        assert_eq!((outcome.raised, outcome.skipped_deleted), (0, 1));
        assert_eq!(count_of(&own, key), None);
    }

    #[test]
    fn a_manual_learn_after_a_delete_revives_the_row() {
        let p = policy();
        let key = KEYS[2];
        let mut a = State::default();
        for i in 0..4 {
            a.learn("dev-a", key.0, key.1, NOW - 300 + i).unwrap();
        }
        assert!(a.forget("dev-a", key.0, key.1, NOW - 100));
        let deleted = merge(&a, &State::default(), NOW, &p);
        assert_eq!(count_of(&deleted, key), None);
        // Device c, which has seen the deletion, picks the word again: it starts from the live counts (none), so 1.
        let mut c = State::default();
        assert_eq!(c.learn("dev-c", key.0, key.1, NOW - 10).unwrap(), 1);
        let revived = merge(&deleted, &c, NOW, &p);
        assert_eq!(count_of(&revived, key), Some(1));
        assert_eq!(revived.live(NOW, 30.0).len(), 1);
    }

    #[test]
    fn an_import_that_raises_a_live_row_still_works_including_after_a_revival() {
        let key = KEYS[3];
        let mut state = State::default();
        state.learn("dev-a", key.0, key.1, NOW - 100).unwrap();
        let outcome = state.apply_import("dev-a", &[item(key)], NOW);
        assert_eq!(
            (outcome.raised, outcome.unchanged, outcome.skipped_deleted),
            (1, 0, 0)
        );
        assert_eq!(count_of(&state, key), Some(IMPORT_COUNT));

        // Deleted, then learned again: the row shows, so a later import raises it like any live row.
        let mut state = State::default();
        state.learn("dev-a", key.0, key.1, NOW - 100).unwrap();
        assert!(state.forget("dev-a", key.0, key.1, NOW - 50));
        assert_eq!(
            state
                .apply_import("dev-a", &[item(key)], NOW)
                .skipped_deleted,
            1
        );
        assert_eq!(state.learn("dev-a", key.0, key.1, NOW + 10).unwrap(), 1);
        let outcome = state.apply_import("dev-a", &[item(key)], NOW + 20);
        assert_eq!((outcome.raised, outcome.skipped_deleted), (1, 0));
        assert_eq!(count_of(&state, key), Some(IMPORT_COUNT));
    }

    #[test]
    fn the_origin_rules_converge_whatever_the_order() {
        let p = policy();
        let key = KEYS[4];
        // a learns and then deletes; b imports before the delete; c learns after the delete; d imports after the delete.
        let mut a = State::default();
        a.learn("dev-a", key.0, key.1, NOW - 100).unwrap();
        assert!(a.forget("dev-a", key.0, key.1, NOW - 50));
        let mut b = State::default();
        b.apply_import("dev-b", &[item(key)], NOW - 90);
        let mut c = State::default();
        c.learn("dev-c", key.0, key.1, NOW - 40).unwrap();
        let mut d = State::default();
        d.apply_import("dev-d", &[item(key)], NOW - 30);
        let states = [&a, &b, &c, &d];
        let reference = merge_all(&states, NOW, &p);
        for order in [[0, 1, 2, 3], [3, 2, 1, 0], [1, 3, 0, 2], [2, 0, 3, 1]] {
            let ordered = [
                states[order[0]],
                states[order[1]],
                states[order[2]],
                states[order[3]],
            ];
            assert_eq!(merge_all(&ordered, NOW, &p), reference, "{order:?}");
        }
        // a's deletion is not final: b's import (before the delete) is a peer copy and comes back; c's learn adds 1 and the
        // shared import slot gives 3, so the row shows at 3 on every device.
        assert_eq!(count_of(&reference, key), Some(IMPORT_COUNT));
        assert_eq!(merge_all(&[&b, &a], NOW, &p), merge_all(&[&a, &b], NOW, &p));
    }

    #[test]
    fn plan_counts_what_a_merge_would_change() {
        let p = policy();
        let mut local = State::default();
        local
            .learn("dev-a", KEYS[0].0, KEYS[0].1, NOW - 100)
            .unwrap();
        local
            .learn("dev-a", KEYS[1].0, KEYS[1].1, NOW - 100)
            .unwrap();
        local
            .learn("dev-a", KEYS[2].0, KEYS[2].1, NOW - 100)
            .unwrap();
        assert!(local.forget("dev-a", KEYS[2].0, KEYS[2].1, NOW - 60));
        let mut peer = State::default();
        peer.learn("dev-b", KEYS[0].0, KEYS[0].1, NOW - 100)
            .unwrap();
        peer.learn("dev-b", KEYS[0].0, KEYS[0].1, NOW - 90).unwrap();
        peer.learn("dev-b", KEYS[1].0, KEYS[1].1, NOW - 100)
            .unwrap();
        // The peer deleted KEYS[1]; local still holds it, so the merge does not remove it (it is not counted at all).
        assert!(peer.forget("dev-b", KEYS[1].0, KEYS[1].1, NOW - 50));
        // The peer learned KEYS[2] after local deleted it: it comes back on local (added back).
        peer.learn("dev-b", KEYS[2].0, KEYS[2].1, NOW - 10).unwrap();
        peer.apply_import("dev-b", &[item(KEYS[3])], NOW - 5);
        assert_eq!(
            plan("dev-a", &local, &[&peer], NOW, &p),
            Plan {
                added: 1,
                added_back: 1,
                raised: 1,
                evicted: 0
            }
        );
        // With room for one row, the three lowest-scoring rows are evicted.
        let small = Policy {
            half_life_days: 30.0,
            capacity: 1,
        };
        assert_eq!(
            plan("dev-a", &local, &[&peer], NOW, &small),
            Plan {
                added: 1,
                added_back: 0,
                raised: 0,
                evicted: 3
            }
        );
    }

    #[test]
    fn reconcile_view_tombstones_removed_rows_and_adds_new_ones() {
        let p = policy();
        let mut sidecar = State::default();
        sidecar
            .learn("dev-a", KEYS[0].0, KEYS[0].1, NOW - 200)
            .unwrap();
        sidecar
            .learn("dev-a", KEYS[1].0, KEYS[1].1, NOW - 200)
            .unwrap();
        let view = vec![
            LocalRow {
                letters: KEYS[0].0.into(),
                text: KEYS[0].1.into(),
                count: 2,
                last_used: NOW - 100,
            },
            LocalRow {
                letters: KEYS[2].0.into(),
                text: KEYS[2].1.into(),
                count: 5,
                last_used: NOW - 10,
            },
        ];
        let reconciled = reconcile_view(&sidecar, &view, "dev-a", NOW);
        assert!(reconciled.rejected.is_empty());
        assert_eq!(count_of(&reconciled.state, KEYS[0]), Some(2));
        assert_eq!(
            count_of(&reconciled.state, KEYS[1]),
            None,
            "removed from the view: deleted"
        );
        assert_eq!(count_of(&reconciled.state, KEYS[2]), Some(5));
        // A peer that still holds the removed row brings it back: the deletion sticks only where every holder deletes.
        let mut peer = State::default();
        peer.learn("dev-b", KEYS[1].0, KEYS[1].1, NOW - 150)
            .unwrap();
        assert_eq!(
            count_of(&merge(&reconciled.state, &peer, NOW, &p), KEYS[1]),
            Some(1)
        );
    }

    #[test]
    fn reconcile_view_replaces_the_own_slot_by_a_later_write_and_reports_bad_rows() {
        let p = policy();
        let mut sidecar = State::default();
        for i in 0..4 {
            sidecar
                .learn("dev-a", KEYS[0].0, KEYS[0].1, NOW - 300 + i)
                .unwrap();
        }
        // The view was lowered explicitly (an adjust) after the last sync: the later write replaces this device's slot.
        // A peer that holds a higher count keeps the effective count at its maximum.
        let view = vec![
            LocalRow {
                letters: KEYS[0].0.into(),
                text: KEYS[0].1.into(),
                count: 1,
                last_used: NOW - 100,
            },
            LocalRow {
                letters: "Bad".into(),
                text: KEYS[1].1.into(),
                count: 1,
                last_used: NOW,
            },
        ];
        let reconciled = reconcile_view(&sidecar, &view, "dev-a", NOW);
        assert_eq!(
            reconciled.rejected,
            vec![Rejection {
                index: 1,
                reason: Reason::Letters
            }]
        );
        assert_eq!(count_of(&reconciled.state, KEYS[0]), Some(1));
        let mut peer = State::default();
        for i in 0..4 {
            peer.learn("dev-b", KEYS[0].0, KEYS[0].1, NOW - 250 + i)
                .unwrap();
        }
        assert_eq!(
            count_of(&merge(&reconciled.state, &peer, NOW, &p), KEYS[0]),
            Some(4)
        );
        assert_eq!(reconciled.state.live_keys().len(), 1);
        assert!(reconciled.state.live_keys().len() == 1);
    }

    #[test]
    fn device_ids_are_checked_the_same_way_everywhere() {
        assert!(valid_device("a1-_"));
        assert!(!valid_device(""));
        assert!(!valid_device("a b"));
        assert!(!valid_device(&"x".repeat(MAX_DEVICE_LEN + 1)));
        assert!(State::default()
            .learn("bad id", KEYS[0].0, KEYS[0].1, NOW)
            .is_err());
    }
}
