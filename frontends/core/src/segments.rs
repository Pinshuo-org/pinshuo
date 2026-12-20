//! Pure state machine for segmented streaming pinyin composition (decision 0021 / ADR 0021): no I/O, no clock, independent of any input method framework.
//!
//! The composition is a **list of segments**: a segment is a run of letters the user types between two spaces. A key press changes the local state at once (local echo), and produces an [`Effect`]
//! for the caller to act on: resolve (ask the Gateway for this segment's candidates) or commit. Resolve results arrive later and come back through [`SegmentedComposition::resolved`]
//! tagged with the segment id and revision number. A result whose revision is behind (the segment was edited afterwards) or whose segment no longer exists is discarded, so results may arrive out of order or late.
//!
//! The cursor is `(segment index, offset within the segment)`, with the offset counted in letters. A segment index equal to the segment count means the "empty position after the last space" (only exists if a trailing space was typed).
//! The user can go back to any segment with [`move_left`](SegmentedComposition::move_left), [`prev_segment`](SegmentedComposition::prev_segment),
//! [`focus_segment`](SegmentedComposition::focus_segment), and insert or delete letters within it; only that segment is resolved again.
//!
//! What a space means is decided by the cursor position (decision 0021 / ADR 0021, item 3):
//! - At the end of the last segment: closes that segment, and the cursor enters the empty position.
//! - Between letters inside a segment: splits the segment here into two.
//! - Otherwise (both ends of a non-last segment, or when a trailing space already exists): confirms the segment (locks it), and the cursor jumps to the end.
//!
//! A space does not commit; commits come from [`commit_all`](SegmentedComposition::commit_all) (Enter) or
//! [`drain_committable`](SegmentedComposition::drain_committable) (window policy).
//!
//! This is a prototype: it is not yet connected to the controller in `pinyin.rs`, and there is no corresponding protocol. See the "implementation status" section of decision 0021.

use std::borrow::Cow;

use crate::keys::KeyScheme;
use crate::syllables;

/// Segment id: unique within one composition, never reused.
pub type SegmentId = u64;

/// Candidate page size, the same as the Gateway's page size (the digit keys 1 to 5 in `pinyin.rs`).
pub const PAGE_SIZE: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentState {
    /// This segment's current revision has no resolve result yet: the raw letters are shown.
    Pending,
    /// Has a resolve result; the selected item is the top candidate or the best item from background merging.
    Stable,
    /// The user confirmed or picked it: later updates must not make the selected item disappear.
    Locked,
}

/// Result of one resolve. `snapshot` only increases: on the same revision, an update whose snapshot number is not higher than the existing result's is ignored (same as 0018).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Resolution {
    pub snapshot: u64,
    pub texts: Vec<String>,
    /// Same length as `texts`; each item is the number of letters consumed when that candidate is selected (decision 0047). Items smaller than the segment's letter count consume only a prefix.
    /// Empty (the backend or an old Gateway did not report it), wrong length, or an item of 0 or above the letter count: all treated as the whole segment; see [`Resolution::normalize`].
    pub consumed: Vec<u32>,
}

impl Resolution {
    /// Tidies `consumed` so it has the same length as `texts`, with each item between 1 and the letter count; invalid ones are treated as the whole segment.
    ///
    /// Fallback inference: when the backend did not report consumed letter counts, the Gateway treats every candidate as the whole segment. If the letters split cleanly into `m` syllables (no half-typed tail),
    /// and the candidates are all Chinese characters with only `n < m` of them, it cannot spell out all the letters (one character per syllable, and `m` is the minimum syllable count),
    /// so its consumption is computed from the first `n` syllables, and when selected the remaining letters become a new segment (decision 0047). Ones containing English, punctuation, or longer words (prediction) are left alone.
    fn normalize(&mut self, letters: &str, keys: KeyScheme) {
        let total = letters.len();
        let whole = u32::try_from(total).unwrap_or(u32::MAX);
        if self.consumed.len() != self.texts.len() {
            self.consumed = vec![whole; self.texts.len()];
        }
        for c in &mut self.consumed {
            if *c == 0 || *c > whole {
                *c = whole;
            }
        }
        let split = keys.split(letters);
        if split.syllables.is_empty() || !split.tail.is_empty() {
            return;
        }
        for (text, c) in self.texts.iter().zip(self.consumed.iter_mut()) {
            if *c != whole || !syllables::all_han(text) {
                continue;
            }
            let n = text.chars().count();
            if n < split.syllables.len() {
                *c = u32::try_from(split.syllables[n - 1].end).unwrap_or(whole);
            }
        }
    }
}

/// Most candidates carried in a [`SegmentReport`] (the same limit as `PinyinReportSelections` in `client.proto`).
pub const REPORT_SHOWN_MAX: usize = 10;

/// One segment the person picked, as reported to the Gateway for the decision events (decision 0054). Taken out of the composition when the segment is committed ([`SegmentedComposition::take_reports`]).
/// It carries what the Gateway cannot see: the letters, which candidate was chosen, where it stood in the list and what else was shown. The Gateway adds nothing about sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentReport {
    /// The letters of the segment as they were when it was picked (for a pick that consumed only a prefix, the letters before the split).
    pub letters: String,
    pub text: String,
    /// Letters the chosen candidate consumed; the length of `letters` for a whole-segment pick.
    pub consumed: u32,
    /// Index of the chosen candidate in the segment's candidate list.
    pub rank: u32,
    /// The first candidates of that list (text and consumed letters), including the chosen one.
    pub shown: Vec<(String, u32)>,
}

/// What a pick that split the segment looked like before the split: the left part keeps only the candidates matching its own letters, so the original list is saved here.
#[derive(Debug, Clone)]
struct PickOrigin {
    letters: String,
    consumed: u32,
    rank: u32,
    shown: Vec<(String, u32)>,
}

/// The first [`REPORT_SHOWN_MAX`] candidates of a list, with the chosen one kept in when it stands further down (the same rule as the Gateway's choice snapshot).
fn shown_of(resolution: &Resolution, chosen: usize) -> Vec<(String, u32)> {
    let item = |i: usize| (resolution.texts[i].clone(), resolution.consumed.get(i).copied().unwrap_or(0));
    let mut shown: Vec<(String, u32)> = (0..resolution.texts.len().min(REPORT_SHOWN_MAX)).map(item).collect();
    if chosen >= REPORT_SHOWN_MAX && chosen < resolution.texts.len() {
        shown.truncate(REPORT_SHOWN_MAX - 1);
        shown.push(item(chosen));
    }
    shown
}

#[derive(Debug, Clone)]
pub struct Segment {
    id: SegmentId,
    letters: String,
    revision: u64,
    /// Revision number of the latest request sent whose result has not come back yet.
    in_flight: Option<u64>,
    resolution: Option<Resolution>,
    chosen: usize,
    user_chosen: bool,
    confirmed: bool,
    /// Candidates for this segment from whole-sentence refinement (decision 0046, item 8): the slice of the whole-sentence parse that connects with the confirmed text on the left and right. They sit at the front of the candidate page.
    refined: Vec<String>,
    /// Set when this segment is the left part of a split pick (see [`PickOrigin`]); cleared when its letters change.
    pick: Option<PickOrigin>,
}

impl Segment {
    fn new(id: SegmentId, letters: String) -> Self {
        Self {
            id,
            letters,
            revision: 0,
            in_flight: None,
            resolution: None,
            chosen: 0,
            user_chosen: false,
            confirmed: false,
            refined: Vec::new(),
            pick: None,
        }
    }

    /// The report for this segment when it is committed (decision 0054): every committed segment that has text. A segment left at its top candidate is reported too (rank 0): committing the sentence accepts it,
    /// and without those the sample would only hold the picks that moved away from the default.
    fn report(&self) -> Option<SegmentReport> {
        let text = self.text()?.to_owned();
        if let Some(origin) = &self.pick {
            return Some(SegmentReport {
                letters: origin.letters.clone(),
                text,
                consumed: origin.consumed,
                rank: origin.rank,
                shown: origin.shown.clone(),
            });
        }
        let resolution = self.resolution.as_ref()?;
        Some(SegmentReport {
            letters: self.letters.clone(),
            text,
            consumed: u32::try_from(self.chosen_consumed()).unwrap_or(u32::MAX),
            rank: u32::try_from(self.chosen).unwrap_or(u32::MAX),
            shown: shown_of(resolution, self.chosen),
        })
    }

    /// Merges whole-sentence refinement candidates into this segment's candidate page: they go first, the rest stays as it is (de-duplicated). Text the user picked is still the selected item; otherwise the first item is selected.
    fn merge_refined(&mut self) {
        if self.refined.is_empty() {
            return;
        }
        let Some(resolution) = self.resolution.as_mut() else {
            return;
        };
        let whole = u32::try_from(self.letters.len()).unwrap_or(u32::MAX);
        let pinned = if self.user_chosen {
            resolution
                .texts
                .get(self.chosen)
                .cloned()
                .zip(resolution.consumed.get(self.chosen).copied())
        } else {
            None
        };
        let mut texts = self.refined.clone();
        let mut consumed = vec![whole; texts.len()];
        for (text, &c) in resolution.texts.iter().zip(&resolution.consumed) {
            let seen = texts.iter().zip(&consumed).any(|(t, &k)| t == text && k == c);
            if !seen {
                texts.push(text.clone());
                consumed.push(c);
            }
        }
        self.chosen = pinned
            .and_then(|(p, c)| {
                texts
                    .iter()
                    .zip(&consumed)
                    .position(|(t, &k)| *t == p && k == c)
            })
            .unwrap_or(0);
        resolution.texts = texts;
        resolution.consumed = consumed;
    }

    /// A segment cut from existing text of a segment (decision 0046): carries that text as the "user-selected" result, and asks the backend for candidates right away;
    /// once candidates arrive, the selected item is still that text (see the protection of user picks in [`SegmentedComposition::resolved`]).
    /// `confirmed` true: this segment is already settled and its state is locked; false: it is the block to be edited next.
    fn seeded(
        id: SegmentId,
        letters: String,
        text: String,
        confirmed: bool,
        effects: &mut Vec<Effect>,
    ) -> Self {
        let mut segment = Self::new(id, letters);
        segment.revision = 1;
        segment.in_flight = Some(1);
        segment.resolution = Some(Resolution {
            snapshot: 0,
            texts: vec![text],
            consumed: vec![u32::try_from(segment.letters.len()).unwrap_or(u32::MAX)],
        });
        segment.user_chosen = true;
        segment.confirmed = confirmed;
        effects.push(Effect::Resolve {
            id,
            revision: 1,
            letters: segment.letters.clone(),
            supersedes: None,
        });
        segment
    }

    /// Installs a ready-made set of candidates on this segment (all of which match its letters as whole segments).
    fn consumed_fill(&mut self, texts: Vec<String>, snapshot: u64) {
        let whole = u32::try_from(self.letters.len()).unwrap_or(u32::MAX);
        self.resolution = Some(Resolution {
            snapshot,
            consumed: vec![whole; texts.len()],
            texts,
        });
    }

    pub fn id(&self) -> SegmentId {
        self.id
    }
    pub fn letters(&self) -> &str {
        &self.letters
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn resolution(&self) -> Option<&Resolution> {
        self.resolution.as_ref()
    }
    pub fn chosen(&self) -> usize {
        self.chosen
    }

    pub fn state(&self) -> SegmentState {
        if self.resolution.is_none() {
            SegmentState::Pending
        } else if self.user_chosen || self.confirmed {
            SegmentState::Locked
        } else {
            SegmentState::Stable
        }
    }

    /// The selected candidate text; `None` when there is no resolve result, or the result has no candidates.
    pub fn text(&self) -> Option<&str> {
        self.resolution
            .as_ref()
            .and_then(|r| r.texts.get(self.chosen))
            .map(String::as_str)
    }

    /// How many letters the selected candidate consumed (decision 0047); the whole segment when there is no resolve result.
    pub fn chosen_consumed(&self) -> usize {
        self.consumed_at(self.chosen)
    }

    /// Number of letters consumed by candidate `index`; if not reported or invalid, it is the whole segment.
    fn consumed_at(&self, index: usize) -> usize {
        let len = self.letters.len();
        self.resolution
            .as_ref()
            .and_then(|r| r.consumed.get(index))
            .map(|&c| c as usize)
            .filter(|&c| c > 0 && c < len)
            .unwrap_or(len)
    }

    /// The selected candidate consumed only a prefix of this segment's letters (the remaining letters have no text yet).
    pub fn is_partial(&self) -> bool {
        self.text().is_some() && self.chosen_consumed() < self.letters.len()
    }

    /// The text this segment shows in the composition: the selected candidate, or the raw letters if there is none (local echo). When the selected candidate consumes only a prefix,
    /// the letters it did not consume follow, and commit likewise, so letters do not vanish (decision 0047).
    pub fn display(&self) -> Cow<'_, str> {
        match self.text() {
            None => Cow::Borrowed(&self.letters),
            Some(text) if !self.is_partial() => Cow::Borrowed(text),
            Some(text) => Cow::Owned(format!("{text}{}", &self.letters[self.chosen_consumed()..])),
        }
    }

    /// Letters changed (or just created): discards the old result and the user's selection, and sends a new resolve request, replacing the old request that has not come back yet.
    fn edited(&mut self, effects: &mut Vec<Effect>) {
        self.revision += 1;
        self.resolution = None;
        self.chosen = 0;
        self.user_chosen = false;
        self.confirmed = false;
        self.pick = None;
        self.refined.clear();
        effects.push(Effect::Resolve {
            id: self.id,
            revision: self.revision,
            letters: self.letters.clone(),
            supersedes: self.in_flight,
        });
        self.in_flight = Some(self.revision);
    }
}

/// Things the state machine asks the caller to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Resolve this segment's letters. `supersedes` is the revision number of the old request for this segment that has not come back yet (a queued request may be cancelled).
    Resolve {
        id: SegmentId,
        revision: u64,
        letters: String,
        supersedes: Option<u64>,
    },
    /// This segment is gone (emptied, merged into another, or the composition was cleared); its request that has not come back does not need to be waited for.
    Cancel { id: SegmentId, revision: u64 },
    /// Commit this text.
    Commit(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    pub segment: usize,
    /// Offset within the segment, in letters (bytes; letters are all ASCII).
    pub offset: usize,
}

/// Commit policy (decision 0021 / ADR 0021, item 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CommitPolicy {
    /// Commit only on [`SegmentedComposition::commit_all`].
    #[default]
    Manual,
    /// When the composition has more than `n` (at least 1) segments, commit the earliest ones that already have results and that the cursor is not in, in order.
    Window(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentView {
    pub id: SegmentId,
    pub letters: String,
    /// The text shown for a segment that is not being edited (the selected candidate, or the raw letters).
    pub text: String,
    pub state: SegmentState,
    pub focused: bool,
}

/// The candidate page of the segment under the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidatesView {
    pub snapshot: u64,
    pub texts: Vec<String>,
    pub page_index: usize,
    pub page_count: usize,
    pub highlight_in_page: usize,
    pub total: usize,
}

/// One cell on the card's segment bar (decision 0046). Without automatic block splitting, each segment is one cell, one to one with `segments`; when it is on,
/// a segment whose letters align per character has one cell per character, and clicking a cell isolates that character for editing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChipView {
    pub text: String,
    pub resolved: bool,
    pub focused: bool,
    /// Which segment this cell belongs to.
    pub segment: usize,
    /// Which character within that segment this cell is; `None` means the cell is the whole segment.
    pub chunk: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentedView {
    pub segments: Vec<SegmentView>,
    pub chips: Vec<ChipView>,
    pub cursor: Cursor,
    /// Preedit given to the application: the segment under the cursor shows its raw letters, the other segments show their selected text, with one space between segments.
    pub preedit: String,
    /// Byte offset of the cursor within `preedit`.
    pub cursor_byte: usize,
    pub candidates: Option<CandidatesView>,
}

/// A whole-sentence refinement (decision 0046, item 8): when the block being edited is surrounded by confirmed segments, the letters of the whole sentence are also sent for resolving;
/// among the whole-sentence candidates that come back, the middle slice whose left side matches the confirmed text on the left and whose right side matches the text on the right is this block's candidate in context.
#[derive(Debug, Clone)]
struct Refine {
    /// Segment number used by the request (taken from the composition's segment numbers; it corresponds to no segment).
    id: SegmentId,
    revision: u64,
    snapshot: u64,
    /// The result has already come back (no need to cancel).
    done: bool,
    /// The segment that was edited.
    target: SegmentId,
    /// The letters of the edited segment at the time the request was sent (used to check how many syllables the middle slice matches).
    letters: String,
    left: String,
    right: String,
}

#[derive(Debug, Clone, Default)]
pub struct SegmentedComposition {
    segments: Vec<Segment>,
    cursor: Cursor,
    /// There is a space after the last segment (the user typed a space and did not delete it afterwards).
    trailing_space: bool,
    next_id: SegmentId,
    /// Automatic block splitting (decision 0046): resolved segments are aligned "one character to one syllable", the screen is split into per-character cells, and clicking one isolates that character. Off by default.
    auto_chunk: bool,
    refine: Option<Refine>,
    /// Segments that have been committed since the last [`take_reports`](Self::take_reports) (decision 0054).
    reports: Vec<SegmentReport>,
    /// The keys the letters are typed with (ADR 0063). Full pinyin unless the composition was started with another scheme.
    keys: KeyScheme,
}

impl SegmentedComposition {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            ..Self::default()
        }
    }

    /// A composition whose letters are keystrokes of `keys` (ADR 0063). [`KeyScheme::Full`] is the same as [`new`](Self::new).
    pub fn with_keys(keys: KeyScheme) -> Self {
        Self {
            keys,
            ..Self::new()
        }
    }

    /// Turns automatic block splitting on or off. Affects only the screen and click selection; existing segments are unchanged.
    pub fn set_auto_chunk(&mut self, on: bool) {
        self.auto_chunk = on;
    }

    pub fn auto_chunk(&self) -> bool {
        self.auto_chunk
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }
    pub fn cursor(&self) -> Cursor {
        self.cursor
    }
    pub fn has_trailing_space(&self) -> bool {
        self.trailing_space
    }

    fn fresh_id(&mut self) -> SegmentId {
        if self.next_id == 0 {
            self.next_id = 1;
        }
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// The cursor is in the empty position (after the last space).
    fn at_slot(&self) -> bool {
        self.cursor.segment == self.segments.len()
    }

    fn end_cursor(&self) -> Cursor {
        let n = self.segments.len();
        if n == 0 || self.trailing_space {
            Cursor {
                segment: n,
                offset: 0,
            }
        } else {
            Cursor {
                segment: n - 1,
                offset: self.segments[n - 1].letters.len(),
            }
        }
    }

    fn remove_segment(&mut self, index: usize, effects: &mut Vec<Effect>) {
        let removed = self.segments.remove(index);
        if let Some(revision) = removed.in_flight {
            effects.push(Effect::Cancel {
                id: removed.id,
                revision,
            });
        }
        if self.segments.is_empty() {
            self.trailing_space = false;
            self.cursor = Cursor::default();
        }
    }

    // -- Input ---------------------------------------------------------------

    /// Inserts a letter at the cursor (accepts only ASCII letters; case-insensitive). When the cursor is in the empty position, a new segment is opened.
    pub fn type_letter(&mut self, c: char) -> Vec<Effect> {
        let c = c.to_ascii_lowercase();
        if !c.is_ascii_lowercase() {
            return Vec::new();
        }
        let mut effects = Vec::new();
        if self.at_slot() {
            let id = self.fresh_id();
            let mut segment = Segment::new(id, c.to_string());
            segment.edited(&mut effects);
            self.segments.push(segment);
            self.trailing_space = false;
            self.cursor = Cursor {
                segment: self.segments.len() - 1,
                offset: 1,
            };
        } else {
            let Cursor { segment, offset } = self.cursor;
            let finished = self.auto_chunk
                && self.segments[segment].confirmed
                && offset == self.segments[segment].letters.len();
            if finished {
                // Panel input: the cursor is at the end of a confirmed (selected) segment, so the new letter starts a new segment, and the earlier choice is not re-judged (decision 0047).
                let id = self.fresh_id();
                let mut next = Segment::new(id, c.to_string());
                next.edited(&mut effects);
                self.segments.insert(segment + 1, next);
                self.cursor = Cursor {
                    segment: segment + 1,
                    offset: 1,
                };
            } else {
                let target = &mut self.segments[segment];
                target.letters.insert(offset, c);
                target.edited(&mut effects);
                self.cursor.offset += 1;
            }
        }
        self.plan_refine(&mut effects);
        effects
    }

    /// Space; the meaning is described in the module docs.
    pub fn space(&mut self) -> Vec<Effect> {
        let n = self.segments.len();
        if n == 0 || self.at_slot() {
            return Vec::new(); // empty composition, or already after a trailing space: pressing space repeatedly produces nothing new
        }
        let Cursor {
            segment: si,
            offset,
        } = self.cursor;
        let len = self.segments[si].letters.len();
        let mut effects = Vec::new();
        if offset > 0 && offset < len {
            let right_letters = self.segments[si].letters.split_off(offset);
            self.segments[si].edited(&mut effects);
            let id = self.fresh_id();
            let mut right = Segment::new(id, right_letters);
            right.edited(&mut effects);
            self.segments.insert(si + 1, right);
            self.cursor = Cursor {
                segment: si + 1,
                offset: 0,
            };
        } else if si == n - 1 && offset == len && !self.trailing_space {
            self.trailing_space = true;
            self.cursor = Cursor {
                segment: n,
                offset: 0,
            };
        } else {
            self.segments[si].confirmed = true;
            self.cursor = self.end_cursor();
        }
        effects
    }

    /// Backspace. In the empty position: deletes the trailing space. At the start of a segment: deletes the space before it and merges this segment into the previous one. Otherwise: deletes the letter before the cursor.
    pub fn backspace(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        let Cursor {
            segment: si,
            offset,
        } = self.cursor;
        if self.segments.is_empty() {
            return effects;
        }
        if self.at_slot() {
            self.trailing_space = false;
            self.cursor = self.end_cursor();
        } else if offset > 0 {
            self.segments[si].letters.remove(offset - 1);
            self.cursor.offset -= 1;
            self.after_letters_removed(si, &mut effects);
        } else if si > 0 {
            self.merge_with_previous(si, &mut effects);
        }
        self.plan_refine(&mut effects);
        effects
    }

    /// Forward delete. At the end of a segment: deletes the space after it (the next segment merges into this one; for the last segment, deletes the trailing space). Otherwise: deletes the letter after the cursor.
    pub fn delete(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.segments.is_empty() || self.at_slot() {
            return effects;
        }
        let Cursor {
            segment: si,
            offset,
        } = self.cursor;
        let len = self.segments[si].letters.len();
        if offset < len {
            self.segments[si].letters.remove(offset);
            self.after_letters_removed(si, &mut effects);
        } else if si + 1 < self.segments.len() {
            self.merge_with_previous(si + 1, &mut effects);
        } else if self.trailing_space {
            self.trailing_space = false;
        }
        self.plan_refine(&mut effects);
        effects
    }

    /// After deleting a letter within a segment: if the segment is now empty it is removed; otherwise it is resolved again.
    fn after_letters_removed(&mut self, si: usize, effects: &mut Vec<Effect>) {
        if self.segments[si].letters.is_empty() {
            self.remove_segment(si, effects);
            if !self.segments.is_empty() {
                // The deleted one was the last segment: the space before it became the trailing space, and the cursor returns to the empty position; otherwise the cursor stays at the start of the next segment.
                if si == self.segments.len() {
                    self.trailing_space = true;
                }
                self.cursor = Cursor {
                    segment: si,
                    offset: 0,
                };
            }
        } else {
            self.segments[si].edited(effects);
        }
    }

    /// Merges segment `si` (`si >= 1`) into the previous one: deletes the space between them. The cursor stays at the joint.
    fn merge_with_previous(&mut self, si: usize, effects: &mut Vec<Effect>) {
        let joined = self.segments[si].letters.clone();
        let join_at = self.segments[si - 1].letters.len();
        self.remove_segment(si, effects);
        let target = &mut self.segments[si - 1];
        target.letters.push_str(&joined);
        target.edited(effects);
        self.cursor = Cursor {
            segment: si - 1,
            offset: join_at,
        };
    }

    // -- Cursor ---------------------------------------------------------------

    /// Moves left one position. From the start of a segment, moving left crosses the space to the end of the previous segment.
    pub fn move_left(&mut self) -> bool {
        let Cursor {
            segment: si,
            offset,
        } = self.cursor;
        if self.segments.is_empty() {
            return false;
        }
        if self.at_slot() {
            self.cursor = Cursor {
                segment: si - 1,
                offset: self.segments[si - 1].letters.len(),
            };
        } else if offset > 0 {
            self.cursor.offset -= 1;
        } else if si > 0 {
            self.cursor = Cursor {
                segment: si - 1,
                offset: self.segments[si - 1].letters.len(),
            };
        } else {
            return false;
        }
        true
    }

    /// Moves right one position. From the end of a segment, moving right crosses the space to the start of the next segment (or the empty position).
    pub fn move_right(&mut self) -> bool {
        let Cursor {
            segment: si,
            offset,
        } = self.cursor;
        if self.segments.is_empty() || self.at_slot() {
            return false;
        }
        let n = self.segments.len();
        if offset < self.segments[si].letters.len() {
            self.cursor.offset += 1;
        } else if si + 1 < n {
            self.cursor = Cursor {
                segment: si + 1,
                offset: 0,
            };
        } else if self.trailing_space {
            self.cursor = Cursor {
                segment: n,
                offset: 0,
            };
        } else {
            return false;
        }
        true
    }

    /// Focuses segment `index` (clicked with the mouse, or keyboard jump by segment); the cursor goes to its end. When `index` equals the segment count and there is a trailing space, the cursor goes to the empty position.
    pub fn focus_segment(&mut self, index: usize) -> bool {
        let n = self.segments.len();
        let target = if index < n {
            Cursor {
                segment: index,
                offset: self.segments[index].letters.len(),
            }
        } else if index == n && self.trailing_space {
            Cursor {
                segment: n,
                offset: 0,
            }
        } else {
            return false;
        };
        let changed = target != self.cursor;
        self.cursor = target;
        changed
    }

    pub fn prev_segment(&mut self) -> bool {
        let n = self.segments.len();
        if n == 0 {
            return false;
        }
        let si = self.cursor.segment;
        if si == 0 {
            return false;
        }
        self.focus_segment(si - 1)
    }

    pub fn next_segment(&mut self) -> bool {
        let si = self.cursor.segment;
        if si >= self.segments.len() {
            return false;
        }
        self.focus_segment(si + 1)
    }

    pub fn home(&mut self) -> bool {
        if self.segments.is_empty() {
            return false;
        }
        let changed = self.cursor != Cursor::default();
        self.cursor = Cursor::default();
        changed
    }

    pub fn end(&mut self) -> bool {
        if self.segments.is_empty() {
            return false;
        }
        let target = self.end_cursor();
        let changed = target != self.cursor;
        self.cursor = target;
        changed
    }

    // -- Selecting candidates ---------------------------------------------------------------

    fn focused_resolved(&mut self) -> Option<&mut Segment> {
        let si = self.cursor.segment;
        self.segments.get_mut(si).filter(|s| s.resolution.is_some())
    }

    /// Moves the highlight to the next candidate (the user picked it; locked).
    pub fn highlight_next(&mut self) -> bool {
        let Some(segment) = self.focused_resolved() else {
            return false;
        };
        let total = segment.resolution.as_ref().map_or(0, |r| r.texts.len());
        if segment.chosen + 1 >= total {
            return false;
        }
        segment.chosen += 1;
        segment.user_chosen = true;
        true
    }

    pub fn highlight_prev(&mut self) -> bool {
        let Some(segment) = self.focused_resolved() else {
            return false;
        };
        if segment.chosen == 0 {
            return false;
        }
        segment.chosen -= 1;
        segment.user_chosen = true;
        true
    }

    /// Pages to the next page (the highlight lands on the first item of the next page).
    pub fn page_down(&mut self) -> bool {
        let Some(segment) = self.focused_resolved() else {
            return false;
        };
        let total = segment.resolution.as_ref().map_or(0, |r| r.texts.len());
        let next = (segment.chosen / PAGE_SIZE + 1) * PAGE_SIZE;
        if next >= total {
            return false;
        }
        segment.chosen = next;
        segment.user_chosen = true;
        true
    }

    pub fn page_up(&mut self) -> bool {
        let Some(segment) = self.focused_resolved() else {
            return false;
        };
        let page = segment.chosen / PAGE_SIZE;
        if page == 0 {
            return false;
        }
        segment.chosen = (page - 1) * PAGE_SIZE;
        segment.user_chosen = true;
        true
    }

    /// Selects item `row` of the current page of the segment under the cursor (a digit key or a mouse click on a candidate). Returns `None` when there is no such item, and nothing changes.
    ///
    /// Selecting a candidate that covers the whole segment confirms the segment, and the cursor jumps to the end. When the selected candidate consumes only a prefix (`consumed` less than the letter count), the segment is split
    /// into two by the number of letters it consumed: the left segment carries the selected text and is locked, no longer re-judged; the remaining letters become a new right segment, with the cursor at its end,
    /// and further typing or selection affects only the right segment (decision 0047). What must be executed (e.g. the right segment's resolve request) is in the return value.
    pub fn select_in_page(&mut self, row: usize) -> Option<Vec<Effect>> {
        let si = self.cursor.segment;
        let segment = self.focused_resolved()?;
        let total = segment.resolution.as_ref().map_or(0, |r| r.texts.len());
        let index = segment.chosen / PAGE_SIZE * PAGE_SIZE + row;
        if row >= PAGE_SIZE || index >= total {
            return None;
        }
        segment.chosen = index;
        segment.user_chosen = true;
        let used = segment.consumed_at(index);
        if used < segment.letters.len() {
            return Some(self.split_after_pick(si, used));
        }
        segment.confirmed = true;
        self.cursor = self.end_cursor();
        Some(Vec::new())
    }

    /// In panel input (automatic block splitting on), after a selection: when all segments are confirmed, have text, and no letters remain (the selected candidate consumed all the pinyin),
    /// the whole composition is committed directly, without needing a space. In other cases (automatic block splitting off, or unconfirmed segments or leftover letters remain) it does nothing.
    /// Called only after [`select_in_page`](Self::select_in_page) really selected an item; the classic path and ordinary streaming mode do not take this route.
    pub fn commit_if_complete(&mut self) -> Vec<Effect> {
        let complete = self.auto_chunk
            && !self.segments.is_empty()
            && self
                .segments
                .iter()
                .all(|s| s.confirmed && s.text().is_some() && !s.is_partial());
        if complete {
            self.commit_all()
        } else {
            Vec::new()
        }
    }

    /// Segment `si` selected a candidate that consumes only the first `used` letters: it is split into left and right segments (see [`select_in_page`](Self::select_in_page)).
    /// The left segment uses those candidates from the original set that consume the same `used` letters (the ones that match its letters as a whole segment), so no request to the backend is needed; the right segment asks the backend for candidates.
    fn split_after_pick(&mut self, si: usize, used: usize) -> Vec<Effect> {
        let old = self.segments.remove(si);
        let mut effects = Vec::new();
        if let Some(revision) = old.in_flight {
            effects.push(Effect::Cancel {
                id: old.id,
                revision,
            });
        }
        let resolution = old.resolution.unwrap_or_default();
        let (mut texts, mut chosen) = (Vec::new(), 0);
        for (i, text) in resolution.texts.iter().enumerate() {
            if resolution.consumed.get(i).map(|&c| c as usize) == Some(used) {
                if i == old.chosen {
                    chosen = texts.len();
                }
                texts.push(text.clone());
            }
        }
        let left_id = self.fresh_id();
        let mut left = Segment::new(left_id, old.letters[..used].to_owned());
        left.pick = Some(PickOrigin {
            letters: old.letters.clone(),
            consumed: u32::try_from(used).unwrap_or(u32::MAX),
            rank: u32::try_from(old.chosen).unwrap_or(u32::MAX),
            shown: shown_of(&resolution, old.chosen),
        });
        left.revision = 1;
        left.consumed_fill(texts, resolution.snapshot);
        left.chosen = chosen;
        left.user_chosen = true;
        left.confirmed = true;
        let right_id = self.fresh_id();
        let mut right = Segment::new(right_id, old.letters[used..].to_owned());
        right.edited(&mut effects);
        let right_len = right.letters.len();
        self.segments.insert(si, left);
        self.segments.insert(si + 1, right);
        self.cursor = Cursor {
            segment: si + 1,
            offset: right_len,
        };
        self.plan_refine(&mut effects);
        effects
    }

    // -- Resolve results ---------------------------------------------------------------

    /// A segment's resolve result has arrived. Returns whether the result was adopted.
    ///
    /// Discarded: the segment no longer exists; the revision number is not the segment's current one (it was edited afterwards); or, on the same revision, the snapshot number is not higher than the existing result's.
    /// Text the user picked does not disappear because of a later update: if it can be found in the new candidates it is carried over; otherwise it is inserted back at its original position.
    pub fn resolved(&mut self, id: SegmentId, revision: u64, resolution: Resolution) -> bool {
        if self.refine.as_ref().is_some_and(|r| r.id == id) {
            return self.refine_resolved(revision, resolution);
        }
        let Some(segment) = self.segments.iter_mut().find(|s| s.id == id) else {
            return false;
        };
        if revision != segment.revision {
            return false;
        }
        if segment.in_flight == Some(revision) {
            segment.in_flight = None;
        }
        if let Some(old) = &segment.resolution {
            if resolution.snapshot <= old.snapshot {
                return false;
            }
        }
        let pinned = if segment.user_chosen {
            segment
                .text()
                .map(str::to_owned)
                .map(|text| (text, segment.chosen_consumed() as u32))
        } else {
            None
        };
        let mut resolution = resolution;
        resolution.normalize(&segment.letters, self.keys);
        match pinned {
            Some((text, used)) => {
                let found = resolution
                    .texts
                    .iter()
                    .zip(&resolution.consumed)
                    .position(|(t, &c)| *t == text && c == used);
                match found {
                    Some(index) => segment.chosen = index,
                    None => {
                        let at = segment.chosen.min(resolution.texts.len());
                        resolution.texts.insert(at, text);
                        resolution.consumed.insert(at, used);
                        segment.chosen = at;
                    }
                }
            }
            None => segment.chosen = 0,
        }
        segment.resolution = Some(resolution);
        segment.merge_refined();
        true
    }

    // -- Commit and clear ---------------------------------------------------------------

    /// Enter: commits the whole composition (segments without resolve results commit their raw letters, consistent with committing pinyin on Enter today), then clears it.
    pub fn commit_all(&mut self) -> Vec<Effect> {
        let text: String = self.segments.iter().map(|s| s.display()).collect();
        let picked: Vec<SegmentReport> = self.segments.iter().filter_map(Segment::report).collect();
        let mut effects = self.clear();
        if !text.is_empty() {
            self.reports.extend(picked);
        }
        if !text.is_empty() {
            effects.push(Effect::Commit(text));
        }
        effects
    }

    /// Enter in panel input: commits the typed raw letters directly as English (the letters of all segments joined, whether or not they have results), then clears it.
    pub fn commit_raw(&mut self) -> Vec<Effect> {
        let text: String = self.segments.iter().map(|s| s.letters.as_str()).collect();
        let mut effects = self.clear();
        if !text.is_empty() {
            effects.push(Effect::Commit(text));
        }
        effects
    }

    /// The segments the person picked that have been committed since the last call, in order (decision 0054). The caller reports them to the Gateway. Esc, raw-letter commits and edits never add to it.
    pub fn take_reports(&mut self) -> Vec<SegmentReport> {
        std::mem::take(&mut self.reports)
    }

    /// Esc: discards the whole composition.
    pub fn clear(&mut self) -> Vec<Effect> {
        let mut effects: Vec<Effect> = self
            .segments
            .iter()
            .filter_map(|s| {
                s.in_flight
                    .map(|revision| Effect::Cancel { id: s.id, revision })
            })
            .collect();
        if let Some(r) = self.refine.take() {
            if !r.done {
                effects.push(Effect::Cancel {
                    id: r.id,
                    revision: r.revision,
                });
            }
        }
        self.segments.clear();
        self.cursor = Cursor::default();
        self.trailing_space = false;
        effects
    }

    /// Window policy: takes out the prefix that may be committed according to `policy`. `Manual` does nothing.
    ///
    /// Only commits segments that have resolve results, and the cursor is not in them or before them (when the cursor returns to a segment, it and the segments after it are not committed).
    pub fn drain_committable(&mut self, policy: CommitPolicy) -> Vec<Effect> {
        let CommitPolicy::Window(limit) = policy else {
            return Vec::new();
        };
        let limit = limit.max(1);
        let mut text = String::new();
        while self.segments.len() > limit
            && self.cursor.segment > 0
            && self.segments[0].resolution.is_some()
        {
            text.push_str(&self.segments[0].display());
            self.reports.extend(self.segments[0].report());
            self.segments.remove(0);
            self.cursor.segment -= 1;
        }
        if text.is_empty() {
            Vec::new()
        } else {
            vec![Effect::Commit(text)]
        }
    }

    // -- Whole-sentence refinement (decision 0046, item 8) -------------------------------------------

    /// Whether this edit should send a whole-sentence refinement request, and if so what: automatic block splitting is on, the segment under the cursor was just edited (it has a resolve request in `effects`),
    /// its letters split completely, every other segment is a locked segment with text, and the whole-sentence letters do not exceed the protocol's 64.
    fn refine_plan(
        &self,
        effects: &[Effect],
    ) -> Option<(SegmentId, String, String, String, String)> {
        if !self.auto_chunk || self.segments.len() < 2 {
            return None;
        }
        let index = self.cursor.segment;
        let mid = self.segments.get(index)?;
        effects
            .iter()
            .find(|e| matches!(e, Effect::Resolve { id, .. } if *id == mid.id))?;
        let split = self.keys.split(&mid.letters);
        if split.syllables.is_empty() || !split.tail.is_empty() {
            return None;
        }
        let (mut left, mut right, mut letters) = (String::new(), String::new(), String::new());
        for (i, segment) in self.segments.iter().enumerate() {
            letters.push_str(&segment.letters);
            if i == index {
                continue;
            }
            if segment.state() != SegmentState::Locked || segment.is_partial() {
                return None;
            }
            let text = segment.text()?;
            if i < index {
                left.push_str(text);
            } else {
                right.push_str(text);
            }
        }
        (letters.len() <= 64).then(|| (mid.id, letters, left, right, mid.letters.clone()))
    }

    /// Issues, replaces or cancels the whole-sentence refinement request as planned by [`refine_plan`](Self::refine_plan).
    fn plan_refine(&mut self, effects: &mut Vec<Effect>) {
        match self.refine_plan(effects) {
            Some((target, sentence, left, right, letters)) => {
                let (id, revision, supersedes) = match self.refine.take() {
                    Some(old) => (
                        old.id,
                        old.revision + 1,
                        (!old.done).then_some(old.revision),
                    ),
                    None => (self.fresh_id(), 1, None),
                };
                effects.push(Effect::Resolve {
                    id,
                    revision,
                    letters: sentence,
                    supersedes,
                });
                self.refine = Some(Refine {
                    id,
                    revision,
                    snapshot: 0,
                    done: false,
                    target,
                    letters,
                    left,
                    right,
                });
            }
            None => {
                if let Some(old) = self.refine.take() {
                    if !old.done {
                        effects.push(Effect::Cancel {
                            id: old.id,
                            revision: old.revision,
                        });
                    }
                }
            }
        }
    }

    /// The whole-sentence refinement result has arrived: among the whole-sentence candidates, takes the one whose left side matches the text on the left, whose right side matches the text on the right, and whose middle slice matches the edited segment's letters,
    /// and merges the middle slice to the front of the edited segment's candidate page. Returns whether the candidate page changed.
    fn refine_resolved(&mut self, revision: u64, resolution: Resolution) -> bool {
        let Some(refine) = self.refine.as_mut() else {
            return false;
        };
        if revision != refine.revision || resolution.snapshot <= refine.snapshot {
            return false;
        }
        refine.snapshot = resolution.snapshot;
        refine.done = true;
        let (target, left, right, letters) = (
            refine.target,
            refine.left.clone(),
            refine.right.clone(),
            refine.letters.clone(),
        );
        let mut middles: Vec<String> = Vec::new();
        for text in &resolution.texts {
            let Some(rest) = text.strip_prefix(left.as_str()) else {
                continue;
            };
            let Some(middle) = rest.strip_suffix(right.as_str()) else {
                continue;
            };
            if !middle.is_empty()
                && self.keys.align(&letters, middle).is_some()
                && !middles.iter().any(|m| m == middle)
            {
                middles.push(middle.to_owned());
            }
        }
        let Some(segment) = self.segments.iter_mut().find(|s| s.id == target) else {
            return false;
        };
        if middles.is_empty() || middles == segment.refined {
            return false;
        }
        segment.refined = middles;
        segment.merge_refined();
        segment.resolution.is_some()
    }

    // -- Automatic block splitting (decision 0046) -------------------------------------------------

    /// Per-character alignment result for segment `index`: it has a resolve result, the selected item is all Chinese characters, and the letters split into exactly the same number of syllables. Counts only with at least two characters (one character is the whole segment).
    fn chunks_of(&self, index: usize) -> Option<Vec<syllables::Chunk>> {
        let segment = self.segments.get(index)?;
        if segment.is_partial() {
            return None;
        }
        let chunks = self.keys.align(&segment.letters, segment.text()?)?;
        (chunks.len() >= 2).then_some(chunks)
    }

    /// The (segment index, character index within the segment) for each cell on the segment bar. Without automatic block splitting, each segment is one cell.
    fn chip_targets(&self) -> Vec<(usize, Option<usize>)> {
        let mut targets = Vec::new();
        for index in 0..self.segments.len() {
            match self.auto_chunk.then(|| self.chunks_of(index)).flatten() {
                Some(chunks) => targets.extend((0..chunks.len()).map(|k| (index, Some(k)))),
                None => targets.push((index, None)),
            }
        }
        targets
    }

    /// Mouse click on cell `chip` of the segment bar. Without automatic block splitting this is just [`focus_segment`](Self::focus_segment).
    /// If the cell is one character within a segment, that character is isolated (see [`isolate`](Self::isolate)); if it is a whole-segment cell, that segment is focused.
    /// Returns (whether the cursor or segments changed, what must be executed).
    pub fn pick_chip(&mut self, chip: usize) -> (bool, Vec<Effect>) {
        if !self.auto_chunk {
            return (self.focus_segment(chip), Vec::new());
        }
        match self.chip_targets().get(chip).copied() {
            Some((index, Some(chunk))) => {
                let effects = self.isolate(index, chunk);
                (!effects.is_empty(), effects)
            }
            Some((index, None)) => (self.focus_segment(index), Vec::new()),
            None => (self.focus_segment(chip), Vec::new()),
        }
    }

    /// Isolates chunk `chunk` of segment `index` (decision 0046): the segment is split by character into left, middle and right segments; the left and right segments keep their original text and are locked,
    /// the middle character becomes the segment under the cursor and immediately asks for its own candidates (the selected item is still the original character), so the user can edit its pinyin directly.
    /// The left and right segments also each ask once for candidates, so later clicks can switch words; the selected item does not change because of this. If there is no resolve result, the segment cannot be aligned per character, or the index is out of range, it does nothing.
    pub fn isolate(&mut self, index: usize, chunk: usize) -> Vec<Effect> {
        let Some(chunks) = self.chunks_of(index) else {
            return Vec::new();
        };
        if chunk >= chunks.len() {
            return Vec::new();
        }
        let old = self.segments.remove(index);
        let text = old.text().unwrap_or_default().to_owned();
        let mut effects = Vec::new();
        if let Some(revision) = old.in_flight {
            effects.push(Effect::Cancel {
                id: old.id,
                revision,
            });
        }
        let mid = &chunks[chunk];
        // (letter range, text range, consumed)
        let mut pieces: Vec<(std::ops::Range<usize>, std::ops::Range<usize>, bool)> = Vec::new();
        if chunk > 0 {
            pieces.push((0..mid.letters.start, 0..mid.text.start, true));
        }
        pieces.push((mid.letters.clone(), mid.text.clone(), false));
        if chunk + 1 < chunks.len() {
            pieces.push((
                mid.letters.end..old.letters.len(),
                mid.text.end..text.len(),
                true,
            ));
        }
        let mid_position = usize::from(chunk > 0);
        let mid_len = mid.letters.len();
        for (offset, (letters, span, confirmed)) in pieces.into_iter().enumerate() {
            let id = self.fresh_id();
            let segment = Segment::seeded(
                id,
                old.letters[letters].to_owned(),
                text[span].to_owned(),
                confirmed,
                &mut effects,
            );
            self.segments.insert(index + offset, segment);
        }
        self.cursor = Cursor {
            segment: index + mid_position,
            offset: mid_len,
        };
        effects
    }

    // -- Screen ---------------------------------------------------------------

    /// Cells on the segment bar. For the segment under the cursor: when it cannot be aligned per character, shows pinyin (split by syllable, so you can see how it was cut); when it can, one cell per character,
    /// with the character corresponding to the syllable under the cursor highlighted.
    fn chips(&self) -> Vec<ChipView> {
        let mut chips = Vec::new();
        for (index, segment) in self.segments.iter().enumerate() {
            let focused = index == self.cursor.segment;
            match self.auto_chunk.then(|| self.chunks_of(index)).flatten() {
                Some(chunks) => {
                    let text = segment.text().unwrap_or_default();
                    let under_cursor = focused.then(|| {
                        chunks
                            .iter()
                            .position(|c| self.cursor.offset <= c.letters.end)
                            .unwrap_or(chunks.len() - 1)
                    });
                    for (k, chunk) in chunks.iter().enumerate() {
                        chips.push(ChipView {
                            text: text[chunk.text.clone()].to_owned(),
                            resolved: true,
                            focused: under_cursor == Some(k),
                            segment: index,
                            chunk: Some(k),
                        });
                    }
                }
                None => {
                    let text = if self.auto_chunk && (focused || segment.text().is_none()) {
                        self.keys.spaced(&segment.letters)
                    } else {
                        segment.display().into_owned()
                    };
                    chips.push(ChipView {
                        text,
                        resolved: segment.state() != SegmentState::Pending,
                        focused,
                        segment: index,
                        chunk: None,
                    });
                }
            }
        }
        chips
    }

    pub fn view(&self) -> SegmentedView {
        let n = self.segments.len();
        let mut preedit = String::new();
        let mut cursor_byte = 0;
        let mut segments = Vec::with_capacity(n);
        for (i, segment) in self.segments.iter().enumerate() {
            if i > 0 {
                preedit.push(' ');
            }
            let focused = i == self.cursor.segment;
            if focused {
                cursor_byte = preedit.len() + self.cursor.offset;
                preedit.push_str(&segment.letters);
            } else {
                preedit.push_str(&segment.display());
            }
            segments.push(SegmentView {
                id: segment.id,
                letters: segment.letters.clone(),
                text: segment.display().into_owned(),
                state: segment.state(),
                focused,
            });
        }
        if self.trailing_space {
            preedit.push(' ');
        }
        if self.at_slot() {
            cursor_byte = preedit.len();
        }
        let candidates = self
            .segments
            .get(self.cursor.segment)
            .and_then(|s| s.resolution.as_ref().map(|r| (s, r)))
            .filter(|(_, r)| !r.texts.is_empty())
            .map(|(s, r)| {
                let total = r.texts.len();
                let page_index = s.chosen / PAGE_SIZE;
                let start = page_index * PAGE_SIZE;
                CandidatesView {
                    snapshot: r.snapshot,
                    texts: r.texts[start..(start + PAGE_SIZE).min(total)].to_vec(),
                    page_index,
                    page_count: total.div_ceil(PAGE_SIZE),
                    highlight_in_page: s.chosen - start,
                    total,
                }
            });
        let chips = self.chips();
        SegmentedView {
            segments,
            chips,
            cursor: self.cursor,
            preedit,
            cursor_byte,
            candidates,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fake resolver: letters → candidates. For letters not in the dictionary, the candidates are the uppercase letters (so they are easy to spot).
    fn lookup(letters: &str) -> Vec<String> {
        let table: &[(&str, &[&str])] = &[
            ("ni", &["你", "尼", "泥"]),
            ("hao", &["好", "号", "浩"]),
            ("nihao", &["你好", "拟好"]),
            ("ma", &["吗", "妈", "马", "骂", "麻", "码", "蚂"]),
            ("nih", &["你h"]),
            ("n", &["嗯", "你"]),
            ("shi", &["是", "世", "事"]),
            ("jie", &["界", "姐", "节"]),
            ("shijie", &["世界", "视界"]),
            ("nihaoshijie", &["你好世界", "你好视界"]),
            ("ha", &["蛤", "哈"]),
            (
                "nihashijie",
                &["你哈世界", "你蛤世界", "拟哈世界", "你哈a世界"],
            ),
        ];
        table
            .iter()
            .find(|(k, _)| *k == letters)
            .map(|(_, v)| v.iter().map(|s| s.to_string()).collect())
            .unwrap_or_else(|| vec![letters.to_uppercase()])
    }

    /// Takes out the `Resolve` requests and hands back results in the order the caller specifies, simulating out-of-order and late arrival.
    #[derive(Default)]
    struct Pending(Vec<(SegmentId, u64, String)>);

    impl Pending {
        fn take(&mut self, effects: Vec<Effect>) -> Vec<Effect> {
            let mut rest = Vec::new();
            for effect in effects {
                match effect {
                    Effect::Resolve {
                        id,
                        revision,
                        letters,
                        ..
                    } => self.0.push((id, revision, letters)),
                    other => rest.push(other),
                }
            }
            rest
        }
        /// Answers the queued requests in the order given by `order` (indices) and returns how many were adopted.
        fn answer(
            &mut self,
            c: &mut SegmentedComposition,
            order: &[usize],
            snapshot: u64,
        ) -> usize {
            order
                .iter()
                .filter(|&&i| {
                    let (id, revision, letters) = self.0[i].clone();
                    c.resolved(
                        id,
                        revision,
                        Resolution {
                            snapshot,
                            texts: lookup(&letters),
                            ..Default::default()
                        },
                    )
                })
                .count()
        }
        fn answer_all(&mut self, c: &mut SegmentedComposition, snapshot: u64) -> usize {
            let order: Vec<usize> = (0..self.0.len()).collect();
            let used = self.answer(c, &order, snapshot);
            self.0.clear();
            used
        }
    }

    fn type_str(c: &mut SegmentedComposition, p: &mut Pending, text: &str) {
        for ch in text.chars() {
            if ch == ' ' {
                let rest = p.take(c.space());
                assert!(rest.is_empty());
            } else {
                let rest = p.take(c.type_letter(ch));
                assert!(rest.is_empty());
            }
        }
    }

    fn texts(c: &SegmentedComposition) -> Vec<String> {
        c.segments()
            .iter()
            .map(|s| s.display().into_owned())
            .collect()
    }

    #[test]
    fn letters_echo_locally_before_any_answer() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihao");
        let view = c.view();
        assert_eq!(view.preedit, "nihao", "shows the raw letters when no answer has arrived");
        assert_eq!(view.cursor_byte, 5);
        assert_eq!(c.segments()[0].state(), SegmentState::Pending);
        assert!(view.candidates.is_none());
        assert_eq!(p.0.len(), 5, "one resolve request per letter");
    }

    #[test]
    fn stale_answers_are_dropped_and_the_latest_wins_in_any_order() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihao");
        // Request indices 0..4 correspond to revisions 1..5; the newest arrives first, the old ones later.
        let used = p.answer(&mut c, &[4, 3, 0, 2, 1], 1);
        assert_eq!(used, 1, "only the latest revision is adopted");
        assert_eq!(texts(&c), vec!["你好"]);
        assert_eq!(c.segments()[0].state(), SegmentState::Stable);
    }

    #[test]
    fn supersedes_names_the_unanswered_request() {
        let mut c = SegmentedComposition::new();
        let first = c.type_letter('n');
        let second = c.type_letter('i');
        assert_eq!(first.len(), 1);
        match (&first[0], &second[0]) {
            (
                Effect::Resolve {
                    revision: r1,
                    supersedes: None,
                    ..
                },
                Effect::Resolve {
                    revision: r2,
                    supersedes: Some(s),
                    ..
                },
            ) => {
                assert_eq!(s, r1, "the second request replaces the first");
                assert!(r2 > r1);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn space_closes_the_last_segment_and_the_next_letter_starts_a_new_one() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        assert_eq!(c.segments().len(), 2);
        assert_eq!(c.segments()[0].letters(), "ni");
        assert_eq!(c.segments()[1].letters(), "hao");
        // Out-of-order reply: the later segment arrives first.
        p.answer_all(&mut c, 1);
        assert_eq!(texts(&c), vec!["你", "好"]);
        assert_eq!(
            c.view().preedit,
            "你 hao",
            "the segment under the cursor shows the raw letters, the others show the selected text"
        );
    }

    #[test]
    fn trailing_space_gives_an_empty_slot_that_backspace_removes() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni ");
        assert!(c.has_trailing_space());
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 0
            }
        );
        assert_eq!(c.view().preedit, "ni ");
        assert!(c.space().is_empty(), "pressing space repeatedly produces nothing new");
        assert!(c.backspace().is_empty());
        assert!(!c.has_trailing_space());
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 0,
                offset: 2
            },
            "backspace only deletes the space; the letters remain"
        );
        assert_eq!(c.segments()[0].letters(), "ni");
    }

    #[test]
    fn editing_one_segment_leaves_the_others_untouched() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ma");
        p.answer_all(&mut c, 1);
        let before: Vec<(SegmentId, u64)> = c
            .segments()
            .iter()
            .map(|s| (s.id(), s.revision()))
            .collect();
        // Back to the first segment: append a letter after "ni"; only this segment is resolved again.
        assert!(c.focus_segment(0));
        let effects = p.take(c.type_letter('h'));
        assert!(effects.is_empty());
        assert_eq!(p.0.len(), 1, "only one resolve request is sent");
        assert_eq!(p.0[0].2, "nih");
        assert_eq!(c.segments()[0].state(), SegmentState::Pending);
        for (segment, (_, revision)) in c.segments().iter().zip(&before).skip(1) {
            assert_eq!(segment.revision(), *revision, "the other segments' revision numbers are unchanged");
            assert_eq!(segment.state(), SegmentState::Stable, "the other segments' results are kept");
        }
        assert_eq!(texts(&c), vec!["nih", "好", "吗"]);
    }

    #[test]
    fn typing_in_the_middle_of_a_segment() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nhao");
        assert!(c.home());
        assert!(c.move_right());
        p.take(c.type_letter('i'));
        assert_eq!(c.segments()[0].letters(), "nihao");
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 0,
                offset: 2
            }
        );
        assert_eq!(c.view().cursor_byte, 2);
    }

    #[test]
    fn space_in_the_middle_splits_the_segment() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihao");
        p.answer_all(&mut c, 1);
        assert_eq!(texts(&c), vec!["你好"]);
        assert!(c.home());
        for _ in 0..2 {
            assert!(c.move_right());
        }
        let effects = c.space();
        let resolves: Vec<_> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::Resolve { letters, .. } => Some(letters.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(resolves, vec!["ni", "hao"], "both segments are resolved again");
        assert_eq!(c.segments().len(), 2);
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 0
            }
        );
        assert!(c
            .segments()
            .iter()
            .all(|s| s.state() == SegmentState::Pending));
    }

    #[test]
    fn backspace_at_a_segment_start_merges_with_the_previous_one() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        let hao_id = c.segments()[1].id();
        let hao_revision = c.segments()[1].revision();
        for _ in 0..3 {
            assert!(c.move_left());
        }
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 0
            }
        );
        let effects = c.backspace();
        assert_eq!(c.segments().len(), 1);
        assert_eq!(c.segments()[0].letters(), "nihao");
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 0,
                offset: 2
            },
            "the cursor stays at the joint"
        );
        assert!(
            effects.contains(&Effect::Cancel {
                id: hao_id,
                revision: hao_revision
            }),
            "the request of the merged segment that has not come back is cancelled: {effects:?}"
        );
        assert!(effects
            .iter()
            .any(|e| matches!(e, Effect::Resolve { letters, .. } if letters == "nihao")));
    }

    #[test]
    fn forward_delete_at_a_segment_end_merges_the_next_segment() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        p.answer_all(&mut c, 1);
        assert!(c.focus_segment(0));
        p.take(c.delete());
        assert_eq!(c.segments().len(), 1);
        assert_eq!(c.segments()[0].letters(), "nihao");
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 0,
                offset: 2
            }
        );
    }

    #[test]
    fn deleting_the_last_letter_removes_the_segment() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni h");
        assert_eq!(c.segments().len(), 2);
        let effects = c.backspace();
        assert_eq!(c.segments().len(), 1, "the second segment is gone once emptied");
        assert!(effects.iter().any(|e| matches!(e, Effect::Cancel { .. })));
        assert!(c.has_trailing_space(), "the space in front of it became the trailing space");
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 0
            },
            "the cursor returns to the empty position"
        );
        assert_eq!(c.view().preedit, "ni ");
    }

    #[test]
    fn deleting_a_middle_segment_keeps_the_cursor_at_the_next_segment_start() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni h ma");
        assert!(c.focus_segment(1));
        c.backspace();
        assert_eq!(c.segments().len(), 2);
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 0
            }
        );
        assert_eq!(c.segments()[1].letters(), "ma");
    }

    #[test]
    fn emptying_the_whole_composition() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "n");
        let effects = c.backspace();
        assert!(c.is_empty());
        assert!(matches!(effects[..], [Effect::Cancel { .. }]));
        assert_eq!(c.cursor(), Cursor::default());
        assert!(c.backspace().is_empty());
        assert!(!c.move_left() && !c.move_right() && !c.home() && !c.end());
    }

    #[test]
    fn cursor_walks_across_segment_boundaries_and_the_trailing_slot() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ");
        let mut seen = vec![c.cursor()];
        while c.move_left() {
            seen.push(c.cursor());
        }
        let expected = [
            (2, 0),
            (1, 3),
            (1, 2),
            (1, 1),
            (1, 0),
            (0, 2),
            (0, 1),
            (0, 0),
        ];
        let expected: Vec<Cursor> = expected
            .iter()
            .map(|&(segment, offset)| Cursor { segment, offset })
            .collect();
        assert_eq!(seen, expected);
        let mut back = vec![c.cursor()];
        while c.move_right() {
            back.push(c.cursor());
        }
        let mut reversed = expected.clone();
        reversed.reverse();
        assert_eq!(back, reversed, "moving right retraces the same path");
    }

    #[test]
    fn segment_jumps_home_and_end() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ma");
        assert!(c.prev_segment());
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 3
            }
        );
        assert!(c.prev_segment());
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 0,
                offset: 2
            }
        );
        assert!(!c.prev_segment());
        assert!(c.next_segment());
        assert!(c.home());
        assert_eq!(c.cursor(), Cursor::default());
        assert!(c.end());
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 2,
                offset: 2
            }
        );
        assert!(!c.next_segment(), "last segment, no trailing space: there is no next segment");
        assert!(!c.focus_segment(3));
    }

    #[test]
    fn choosing_a_candidate_locks_the_segment_and_survives_later_updates() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        p.answer_all(&mut c, 1);
        assert!(c.focus_segment(0));
        let page = c.view().candidates.expect("the cursor segment has candidates");
        assert_eq!(page.texts, vec!["你", "尼", "泥"]);
        assert!(c.select_in_page(1).is_some());
        assert_eq!(c.segments()[0].display(), "尼");
        assert_eq!(c.segments()[0].state(), SegmentState::Locked);
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 3
            },
            "selecting confirms and jumps to the end"
        );

        // Updates arriving later on the same revision: the candidate order changed, and the user's chosen "尼" follows it.
        let seg = &c.segments()[0];
        let (id, rev) = (seg.id(), seg.revision());
        let updated = Resolution {
            snapshot: 2,
            texts: vec!["泥".into(), "你".into(), "尼".into(), "拟".into()],
            ..Default::default()
        };
        assert!(c.resolved(id, rev, updated));
        assert_eq!(c.segments()[0].display(), "尼");
        // The selected text is not in the new candidates: it is inserted back at its original position and does not vanish.
        let gone = Resolution {
            snapshot: 3,
            texts: vec!["泥".into(), "你".into(), "拟".into()],
            ..Default::default()
        };
        assert!(c.resolved(id, rev, gone));
        assert_eq!(c.segments()[0].display(), "尼");
        // An update whose snapshot number does not increase is ignored.
        assert!(!c.resolved(
            id,
            rev,
            Resolution {
                snapshot: 3,
                texts: vec!["x".into()],
                ..Default::default()
            }
        ));
        assert_eq!(c.segments()[0].display(), "尼");
    }

    #[test]
    fn editing_a_locked_segment_drops_the_choice() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni ");
        p.answer_all(&mut c, 1);
        assert!(c.focus_segment(0));
        assert!(c.select_in_page(2).is_some());
        assert_eq!(c.segments()[0].display(), "泥");
        assert!(c.focus_segment(0));
        p.take(c.type_letter('h'));
        assert_eq!(c.segments()[0].state(), SegmentState::Pending);
        assert_eq!(c.segments()[0].display(), "nih", "the letters changed, so the original selection is void");
    }

    #[test]
    fn highlight_pages_and_digit_selection() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ma");
        p.answer_all(&mut c, 1);
        let view = c.view();
        let page = view.candidates.expect("has candidates");
        assert_eq!((page.page_index, page.page_count, page.total), (0, 2, 7));
        assert_eq!(page.texts.len(), 5);
        assert!(c.page_down());
        let page = c.view().candidates.expect("second page");
        assert_eq!((page.page_index, page.highlight_in_page), (1, 0));
        assert_eq!(page.texts, vec!["码", "蚂"]);
        assert!(!c.page_down(), "there is no third page");
        assert!(c.select_in_page(2).is_none(), "the second page has only two items");
        assert!(c.select_in_page(1).is_some());
        assert_eq!(c.segments()[0].display(), "蚂");
        assert!(c.page_up());
        assert!(c.highlight_next());
        assert!(c.highlight_prev());
    }

    #[test]
    fn space_in_a_non_last_segment_confirms_and_jumps_to_the_end() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ma");
        p.answer_all(&mut c, 1);
        assert!(c.focus_segment(0));
        assert!(c.space().is_empty());
        assert_eq!(c.segments()[0].state(), SegmentState::Locked);
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 2,
                offset: 2
            },
            "jumps to the end"
        );
        assert_eq!(
            c.segments()[1].state(),
            SegmentState::Stable,
            "other segments are unaffected"
        );
    }

    #[test]
    fn confirming_a_pending_segment_locks_it_once_the_answer_arrives() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        assert!(c.focus_segment(0));
        c.space();
        assert_eq!(c.segments()[0].state(), SegmentState::Pending);
        p.answer_all(&mut c, 1);
        assert_eq!(c.segments()[0].state(), SegmentState::Locked);
    }

    #[test]
    fn enter_commits_everything_and_unanswered_segments_commit_their_letters() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ma");
        // Only answers the first two segments.
        p.answer(&mut c, &[1, 3, 4, 5, 6, 7, 8][..0], 1);
        let (ni, hao) = (c.segments()[0].clone(), c.segments()[1].clone());
        c.resolved(
            ni.id(),
            ni.revision(),
            Resolution {
                snapshot: 1,
                texts: lookup("ni"),
                ..Default::default()
            },
        );
        c.resolved(
            hao.id(),
            hao.revision(),
            Resolution {
                snapshot: 1,
                texts: lookup("hao"),
                ..Default::default()
            },
        );
        let effects = c.commit_all();
        assert!(effects.contains(&Effect::Commit("你好ma".into())));
        assert!(
            effects.iter().any(|e| matches!(e, Effect::Cancel { .. })),
            "the request that has not come back is cancelled"
        );
        assert!(c.is_empty());
    }

    #[test]
    fn escape_clears_and_cancels_in_flight_requests() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        let effects = c.clear();
        assert_eq!(effects.len(), 2);
        assert!(effects.iter().all(|e| matches!(e, Effect::Cancel { .. })));
        assert!(c.is_empty());
        // A late reply finds no segment and is discarded.
        assert_eq!(p.answer_all(&mut c, 1), 0);
    }

    #[test]
    fn a_late_answer_for_a_removed_segment_is_dropped() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni h");
        c.backspace();
        // Request 3 (the "h" request) belongs to a segment that has been deleted.
        let (id, revision, _) = p.0[2].clone();
        assert!(!c.resolved(
            id,
            revision,
            Resolution {
                snapshot: 1,
                texts: vec!["好".into()],
                ..Default::default()
            }
        ));
    }

    #[test]
    fn window_policy_commits_the_front_but_never_under_or_after_the_cursor() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ma ni ");
        p.answer_all(&mut c, 1);
        assert_eq!(c.segments().len(), 4);
        assert!(c.drain_committable(CommitPolicy::Manual).is_empty());

        // Cursor back to segment 1: it and everything after it must not be committed.
        assert!(c.focus_segment(0));
        assert!(c.drain_committable(CommitPolicy::Window(2)).is_empty());
        assert_eq!(c.segments().len(), 4);

        // Cursor at the end: commits the earliest ones, until only 2 segments remain.
        assert!(c.end());
        let effects = c.drain_committable(CommitPolicy::Window(2));
        assert_eq!(effects, vec![Effect::Commit("你好".into())]);
        assert_eq!(c.segments().len(), 2);
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 2,
                offset: 0
            },
            "the cursor index shifts left accordingly"
        );
    }

    #[test]
    fn window_policy_waits_for_unanswered_front_segments() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ma ");
        assert!(
            c.drain_committable(CommitPolicy::Window(1)).is_empty(),
            "the first segment has no resolve result yet"
        );
        let ni = c.segments()[0].clone();
        c.resolved(
            ni.id(),
            ni.revision(),
            Resolution {
                snapshot: 1,
                texts: lookup("ni"),
                ..Default::default()
            },
        );
        let effects = c.drain_committable(CommitPolicy::Window(1));
        assert_eq!(
            effects,
            vec![Effect::Commit("你".into())],
            "the later segments are not resolved; the commit stops here"
        );
    }

    #[test]
    fn non_letters_are_ignored_and_case_is_folded() {
        let mut c = SegmentedComposition::new();
        assert!(c.type_letter('1').is_empty());
        assert!(c.type_letter('\'').is_empty());
        assert!(c.is_empty());
        c.type_letter('N');
        c.type_letter('I');
        assert_eq!(c.segments()[0].letters(), "ni");
    }

    #[test]
    fn view_reports_states_and_the_cursor_inside_the_focused_segment() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        let (ni, _) = (c.segments()[0].clone(), ());
        c.resolved(
            ni.id(),
            ni.revision(),
            Resolution {
                snapshot: 1,
                texts: lookup("ni"),
                ..Default::default()
            },
        );
        let view = c.view();
        assert_eq!(view.preedit, "你 hao");
        assert_eq!(view.cursor_byte, "你 hao".len(), "the cursor is at the end of the last segment");
        assert_eq!(view.segments[0].state, SegmentState::Stable);
        assert_eq!(view.segments[1].state, SegmentState::Pending);
        assert!(view.segments[1].focused && !view.segments[0].focused);
        assert!(c.move_left());
        assert_eq!(c.view().cursor_byte, "你 ha".len());
        assert!(c.focus_segment(0));
        let view = c.view();
        assert_eq!(
            view.preedit, "ni hao",
            "cursor moved to the first segment: it shows raw letters, the second shows its own text"
        );
        assert_eq!(view.cursor_byte, 2);
    }

    // -- Automatic block splitting (decision 0046) -------------------------------------------

    /// After typing `nihaoshijie`, with whole-sentence parsing giving "你好世界", the cursor is at the end of the segment.
    fn sentence() -> (SegmentedComposition, Pending) {
        let mut c = SegmentedComposition::new();
        c.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihaoshijie");
        p.answer_all(&mut c, 1);
        (c, p)
    }

    fn chips(c: &SegmentedComposition) -> Vec<(String, bool)> {
        c.view()
            .chips
            .iter()
            .map(|chip| (chip.text.clone(), chip.focused))
            .collect()
    }

    #[test]
    fn auto_chunk_off_keeps_one_chip_per_segment() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihaoshijie");
        p.answer_all(&mut c, 1);
        let view = c.view();
        assert_eq!(view.chips.len(), 1);
        assert_eq!(view.chips[0].text, "你好世界");
        let (changed, effects) = c.pick_chip(0);
        assert!(
            !changed && effects.is_empty(),
            "the clicked segment is the one under the cursor: nothing changed"
        );
    }

    #[test]
    fn auto_chunk_shows_one_chip_per_character_of_an_aligned_segment() {
        let (c, _) = sentence();
        assert_eq!(
            chips(&c),
            vec![
                ("你".to_owned(), false),
                ("好".to_owned(), false),
                ("世".to_owned(), false),
                ("界".to_owned(), true)
            ],
            "cursor at the segment end: the syllable of the last character is highlighted"
        );
    }

    #[test]
    fn pending_or_unaligned_segments_show_syllable_spaced_letters() {
        let mut c = SegmentedComposition::new();
        c.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihaosh");
        assert_eq!(chips(&c), vec![("ni hao sh".to_owned(), true)]);
    }

    #[test]
    fn clicking_a_character_isolates_it_with_both_sides_locked() {
        let (mut c, mut p) = sentence();
        let (changed, effects) = c.pick_chip(1); // second chip: 好
        assert!(changed);
        let rest = p.take(effects);
        assert!(rest.is_empty());
        let letters: Vec<&str> = c.segments().iter().map(|s| s.letters()).collect();
        assert_eq!(letters, ["ni", "hao", "shijie"]);
        assert_eq!(texts(&c), vec!["你", "好", "世界"], "the text is kept as is");
        let states: Vec<SegmentState> = c.segments().iter().map(|s| s.state()).collect();
        assert_eq!(
            states,
            [
                SegmentState::Locked,
                SegmentState::Locked,
                SegmentState::Locked
            ]
        );
        assert!(
            c.segments()[0].confirmed && !c.segments()[1].confirmed && c.segments()[2].confirmed
        );
        assert_eq!(
            c.cursor(),
            Cursor {
                segment: 1,
                offset: 3
            },
            "the cursor is at the end of the pinyin of the isolated character"
        );
        assert_eq!(p.0.len(), 3, "each of the three segments asks for candidates once");
    }

    #[test]
    fn isolated_pieces_keep_their_text_when_candidates_arrive() {
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(2); // third chip: 世
        p.take(effects);
        p.answer_all(&mut c, 2);
        assert_eq!(texts(&c), vec!["你好", "世", "界"]);
        let view = c.view();
        assert_eq!(
            view.candidates.unwrap().texts,
            ["是", "世", "事"],
            "the character under the cursor has its own candidate page; the selected item is still the original character"
        );
    }

    #[test]
    fn editing_the_isolated_middle_leaves_the_sides_alone() {
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(1); // second chip: 好 -> the middle is hao
        p.take(effects);
        p.answer_all(&mut c, 2);
        // Change hao to ha: backspace one letter; only this segment is recomputed.
        let effects = c.backspace();
        assert_eq!(effects.len(), 2, "this segment's own request plus one whole-sentence refinement request");
        p.take(effects);
        assert_eq!(c.segments()[1].letters(), "ha");
        assert_eq!(c.segments()[1].state(), SegmentState::Pending);
        assert_eq!(c.segments()[0].text(), Some("你"));
        assert_eq!(c.segments()[2].text(), Some("世界"));
        assert_eq!(
            p.0.len(),
            2,
            "one request for the edited segment and one whole-sentence refinement request (see the test below for what it does)"
        );
        assert_eq!(p.0[1].2, "nihashijie");
    }

    /// Isolates 好 and changes hao to ha: returns (composition, pending requests). Request 0 is this segment's own; request 1 is the whole-sentence refinement.
    fn edited_middle() -> (SegmentedComposition, Pending) {
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(1);
        p.take(effects);
        p.answer_all(&mut c, 2);
        let effects = c.backspace();
        p.take(effects);
        assert_eq!(p.0.len(), 2);
        (c, p)
    }

    #[test]
    fn sentence_refinement_puts_the_in_context_candidates_first() {
        let (mut c, mut p) = edited_middle();
        // Among this segment's own candidates 蛤 comes first; in the whole sentence 你哈世界 ranks first, so 哈 is moved to the front.
        assert_eq!(p.answer(&mut c, &[0], 3), 1);
        assert_eq!(c.view().candidates.unwrap().texts, ["蛤", "哈"]);
        assert_eq!(p.answer(&mut c, &[1], 4), 1);
        let view = c.view();
        assert_eq!(view.candidates.unwrap().texts, ["哈", "蛤"]);
        assert_eq!(
            texts(&c),
            vec!["你", "哈", "世界"],
            "the selected item follows, changing to the spelling in the whole sentence"
        );
        // The left-side mismatch ("拟哈世界") and the middle with an extra letter ("你哈a世界") do not count.
    }

    #[test]
    fn sentence_refinement_arriving_first_is_applied_when_the_segment_resolves() {
        let (mut c, mut p) = edited_middle();
        assert_eq!(
            p.answer(&mut c, &[1], 3),
            0,
            "this segment has no candidate page of its own yet; the whole-sentence refinement result is stored for now"
        );
        assert_eq!(p.answer(&mut c, &[0], 4), 1);
        assert_eq!(c.view().candidates.unwrap().texts, ["哈", "蛤"]);
    }

    #[test]
    fn a_new_edit_supersedes_the_old_refinement_and_drops_its_late_answer() {
        let (mut c, mut p) = edited_middle();
        let effects = c.type_letter('o'); // changed back to hao
        let supersedes: Vec<Option<u64>> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::Resolve {
                    letters,
                    supersedes,
                    ..
                } if letters == "nihaoshijie" => Some(*supersedes),
                _ => None,
            })
            .collect();
        assert_eq!(supersedes, [Some(1)], "the old revision of the whole-sentence refinement is superseded");
        p.take(effects);
        // The old whole-sentence result (revision 1) arrives late: discarded.
        assert_eq!(p.answer(&mut c, &[1], 5), 0);
    }

    #[test]
    fn no_refinement_without_locked_neighbours_or_when_the_syllable_is_unfinished() {
        // Only one segment: no neighbours.
        let mut c = SegmentedComposition::new();
        c.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihao");
        assert_eq!(p.0.len(), 5);
        // Neighbour not locked (an ordinary pending segment): not sent.
        let mut c = SegmentedComposition::new();
        c.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        assert!(p.0.iter().all(|(_, _, letters)| letters.len() <= 3));
        // Neighbour locked, but the edited segment still has an unfinished syllable (sh): not sent.
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(1);
        p.take(effects);
        p.0.clear();
        for ch in ['s', 'h'] {
            let effects = c.type_letter(ch);
            p.take(effects);
        }
        assert!(
            p.0.iter().all(|(_, _, letters)| letters.len() <= 8),
            "only this segment's own request, no whole-sentence request"
        );
    }

    #[test]
    fn escape_cancels_a_refinement_that_is_still_out() {
        let (mut c, _p) = edited_middle();
        let effects = c.clear();
        let cancels = effects
            .iter()
            .filter(|e| matches!(e, Effect::Cancel { .. }))
            .count();
        assert!(cancels >= 2, "both this segment's request and the whole-sentence refinement request must be cancelled");
    }

    #[test]
    fn clicking_the_first_or_last_character_makes_two_segments() {
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(0); // first chip: 你
        p.take(effects);
        let letters: Vec<&str> = c.segments().iter().map(|s| s.letters()).collect();
        assert_eq!(letters, ["ni", "haoshijie"]);
        assert_eq!(c.cursor().segment, 0);
        assert_eq!(texts(&c), vec!["你", "好世界"]);

        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(3); // fourth chip: 界
        p.take(effects);
        let letters: Vec<&str> = c.segments().iter().map(|s| s.letters()).collect();
        assert_eq!(letters, ["nihaoshi", "jie"]);
        assert_eq!(c.cursor().segment, 1);
    }

    #[test]
    fn merging_isolated_pieces_back_re_resolves_them_as_one() {
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(2); // third chip: 世
        p.take(effects);
        p.answer_all(&mut c, 2);
        // Delete at the end of 世 (shi) merges it with the following 界 (jie), becoming one segment, shijie, which is resolved again.
        let effects = c.delete();
        p.take(effects);
        let letters: Vec<&str> = c.segments().iter().map(|s| s.letters()).collect();
        assert_eq!(letters, ["nihao", "shijie"]);
        p.answer_all(&mut c, 3);
        assert_eq!(texts(&c), vec!["你好", "世界"]);
    }

    #[test]
    fn a_single_character_segment_is_one_chip_and_picking_it_only_focuses() {
        let (mut c, mut p) = sentence();
        let (_, effects) = c.pick_chip(0); // first chip: 你, split off
        p.take(effects);
        p.answer_all(&mut c, 2);
        assert!(c.focus_segment(1));
        // Now: 你 | 好世界 ; chips = 你 (single-character whole cell) + 好 世 界
        let (changed, effects) = c.pick_chip(0);
        assert!(changed && effects.is_empty());
        assert_eq!(c.cursor().segment, 0);
    }

    #[test]
    fn unaligned_text_is_one_chip_and_cannot_be_isolated() {
        let mut c = SegmentedComposition::new();
        c.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nih");
        p.answer_all(&mut c, 1); // the candidate is 你h: not all Chinese characters
        assert_eq!(chips(&c).len(), 1);
        assert!(c.isolate(0, 0).is_empty());
    }
    // -- Candidates that consume only a prefix when selected (decision 0047) ------------------------------------------

    /// One segment `nihaoshijie`; candidates carry consumed letter counts: the whole sentence 11, "你好" consumes the first 5, "你" consumes the first 2.
    fn prefix_segment(auto_chunk: bool) -> (SegmentedComposition, Pending) {
        let mut c = SegmentedComposition::new();
        c.set_auto_chunk(auto_chunk);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihaoshijie");
        let (id, revision, letters) = p.0.last().cloned().unwrap();
        assert_eq!(letters, "nihaoshijie");
        p.0.clear();
        assert!(c.resolved(
            id,
            revision,
            Resolution {
                snapshot: 1,
                texts: vec!["你好世界".into(), "你好".into(), "你".into()],
                consumed: vec![11, 5, 2],
            }
        ));
        (c, p)
    }

    fn resolve_letters(effects: &[Effect]) -> Vec<&str> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Resolve { letters, .. } => Some(letters.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn picking_a_prefix_candidate_splits_off_the_rest_and_typing_only_touches_the_rest() {
        for auto_chunk in [true, false] {
            let (mut c, mut p) = prefix_segment(auto_chunk);
            let effects = c.select_in_page(1).expect("second item exists"); // 你好, consumes the first 5 letters
            assert!(resolve_letters(&effects).contains(&"shijie"), "the remaining letters ask the backend for candidates");
            assert_eq!(c.segments().len(), 2);
            let (left, right) = (&c.segments()[0], &c.segments()[1]);
            assert_eq!((left.letters(), left.display().as_ref()), ("nihao", "你好"));
            assert_eq!(left.state(), SegmentState::Locked);
            assert_eq!((right.letters(), right.state()), ("shijie", SegmentState::Pending));
            assert_eq!(c.cursor(), Cursor { segment: 1, offset: 6 }, "the cursor lands at the end of the remaining segment");
            let left_revision = left.revision();
            p.take(effects);

            // Keep typing: only the right segment is resolved again; the left segment's selection and revision number do not change, and no whole-string request is made.
            let effects = c.type_letter('x');
            assert_eq!(resolve_letters(&effects), vec!["shijiex"]);
            assert_eq!(c.segments().len(), 2);
            assert_eq!(c.segments()[0].display(), "你好");
            assert_eq!(c.segments()[0].revision(), left_revision);
            assert_eq!(c.segments()[1].letters(), "shijiex");
        }
    }

    #[test]
    fn the_left_piece_of_a_split_keeps_only_candidates_that_fit_its_letters() {
        let (mut c, _) = prefix_segment(true);
        c.select_in_page(1).unwrap();
        let left = c.segments()[0].resolution().unwrap();
        assert_eq!(left.texts, vec!["你好"]);
        assert_eq!(left.consumed, vec![5]);
        assert!(c.focus_segment(0));
        assert_eq!(c.view().candidates.unwrap().texts, vec!["你好"]);
    }

    // -- Reports of picked segments (decision 0054) -------------------------------------------------------------------

    #[test]
    fn committed_segments_are_reported_picked_or_left_at_the_default() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        p.answer_all(&mut c, 1);
        assert!(c.focus_segment(0));
        assert!(c.select_in_page(1).is_some()); // 尼, the second candidate of "ni"
        assert!(c.take_reports().is_empty(), "nothing is reported before the commit");
        c.commit_all();
        let reports = c.take_reports();
        assert_eq!(reports.len(), 2, "the second segment was left at its top candidate and is reported too: {reports:?}");
        let r = &reports[0];
        assert_eq!((r.letters.as_str(), r.text.as_str(), r.consumed, r.rank), ("ni", "尼", 2, 1));
        assert_eq!((reports[1].letters.as_str(), reports[1].rank), ("hao", 0), "kept at the default: rank 0");
        assert_eq!(r.shown, vec![("你".to_string(), 2), ("尼".to_string(), 2), ("泥".to_string(), 2)]);
        assert!(c.take_reports().is_empty(), "taking them empties the list");
    }

    #[test]
    fn nothing_is_reported_for_esc_or_for_raw_letters() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao");
        p.answer_all(&mut c, 1);
        assert!(c.focus_segment(0));
        c.select_in_page(1).unwrap();
        c.clear();
        assert!(c.take_reports().is_empty(), "Esc discards the composition: nothing was committed");

        type_str(&mut c, &mut p, "ni hao");
        p.answer_all(&mut c, 2);
        assert!(c.focus_segment(0));
        c.select_in_page(0).unwrap();
        c.commit_raw();
        assert!(c.take_reports().is_empty(), "raw letters committed as English are not a pinyin decision");
    }

    #[test]
    fn a_pick_that_split_the_segment_reports_the_list_as_it_was_before_the_split() {
        let (mut c, mut p) = prefix_segment(true);
        let effects = c.select_in_page(1).unwrap(); // 你好, rank 1, consumes the first 5 letters of nihaoshijie
        p.take(effects);
        c.commit_all();
        let reports = c.take_reports();
        assert_eq!(reports.len(), 1, "the remaining letters were not picked: {reports:?}");
        let r = &reports[0];
        assert_eq!((r.letters.as_str(), r.text.as_str(), r.consumed, r.rank), ("nihaoshijie", "你好", 5, 1));
        assert_eq!(
            r.shown,
            vec![("你好世界".to_string(), 11), ("你好".to_string(), 5), ("你".to_string(), 2)],
            "the whole list, not the one the left piece keeps"
        );
    }

    #[test]
    fn editing_a_picked_segment_takes_the_pick_back() {
        let (mut c, mut p) = prefix_segment(false);
        p.take(c.select_in_page(1).unwrap());
        assert!(c.focus_segment(0));
        p.take(c.type_letter('x')); // changes the letters of the left piece: its pick no longer stands
        c.commit_all();
        assert!(c.take_reports().is_empty());
    }

    #[test]
    fn the_window_policy_reports_the_segments_it_pushes_out() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "ni hao ma shi ");
        p.answer_all(&mut c, 1);
        assert!(c.focus_segment(0));
        assert!(c.select_in_page(0).is_some()); // the cursor goes to the end of the composition
        let effects = c.drain_committable(CommitPolicy::Window(2));
        assert_eq!(effects, vec![Effect::Commit("你好".into())]);
        let reports = c.take_reports();
        assert_eq!(reports.len(), 2, "the two segments pushed out are reported, the ones still in the window are not: {reports:?}");
        assert_eq!((reports[0].letters.as_str(), reports[0].text.as_str(), reports[0].rank), ("ni", "你", 0));
        assert_eq!((reports[1].letters.as_str(), reports[1].rank), ("hao", 0));
    }

    #[test]
    fn the_chosen_candidate_stays_in_the_shown_list_when_it_stands_far_down() {
        let texts: Vec<String> = (0..15).map(|i| format!("字{i}")).collect();
        let resolution = Resolution { snapshot: 1, texts, consumed: vec![2; 15] };
        let shown = shown_of(&resolution, 12);
        assert_eq!(shown.len(), REPORT_SHOWN_MAX);
        assert_eq!(shown[8].0, "字8");
        assert_eq!(shown[9], ("字12".to_string(), 2), "the pick takes the last place");
        assert_eq!(shown_of(&resolution, 3).len(), REPORT_SHOWN_MAX);
        assert_eq!(shown_of(&resolution, 3)[9].0, "字9");
    }

    #[test]
    fn picking_a_whole_candidate_does_not_split() {
        let (mut c, _) = prefix_segment(true);
        let effects = c.select_in_page(0).unwrap();
        assert!(effects.is_empty());
        assert_eq!(c.segments().len(), 1);
        assert_eq!(c.segments()[0].display(), "你好世界");
    }

    #[test]
    fn highlighting_a_prefix_candidate_never_drops_the_rest_of_the_letters() {
        let (mut c, _) = prefix_segment(true);
        assert!(c.highlight_next()); // 你好, consumes only the first 5 letters
        assert_eq!(c.segments()[0].display(), "你好shijie");
        assert!(c.segments()[0].is_partial());
        assert_eq!(c.view().segments[0].text, "你好shijie");
        let effects = c.commit_all();
        assert_eq!(effects, vec![Effect::Commit("你好shijie".into())]);
    }

    #[test]
    fn a_prefix_candidate_is_not_chunked_or_used_as_refinement_context() {
        let (mut c, _) = prefix_segment(true);
        assert!(c.highlight_next());
        assert_eq!(chips(&c).len(), 1, "candidates that do not match the whole segment are not split per character");
        assert!(c.isolate(0, 0).is_empty());
    }

    #[test]
    fn typing_after_a_confirmed_segment_starts_a_new_one_only_in_panel_mode() {
        for auto_chunk in [true, false] {
            let mut c = SegmentedComposition::new();
            c.set_auto_chunk(auto_chunk);
            let mut p = Pending::default();
            type_str(&mut c, &mut p, "nihao");
            p.answer_all(&mut c, 1);
            assert!(c.select_in_page(0).is_some());
            assert_eq!(c.segments()[0].display(), "你好");
            let revision = c.segments()[0].revision();
            let effects = c.type_letter('s');
            if auto_chunk {
                assert_eq!(c.segments().len(), 2, "confirmed segments are not appended to");
                assert_eq!(c.segments()[0].display(), "你好");
                assert_eq!(c.segments()[0].revision(), revision);
                assert_eq!(c.cursor(), Cursor { segment: 1, offset: 1 });
                assert_eq!(resolve_letters(&effects), vec!["s"]);
            } else {
                assert_eq!(c.segments().len(), 1, "0021: appended to the same segment; the selection is void");
                assert_eq!(c.segments()[0].letters(), "nihaos");
                assert_eq!(c.segments()[0].state(), SegmentState::Pending);
            }
        }
    }

    #[test]
    fn a_bad_consumed_list_is_read_as_whole_segments() {
        // The texts are not fewer than the syllables, so inference does not treat them as prefixes: a bad consumed value means the whole segment.
        for consumed in [vec![], vec![5], vec![0, 0, 0], vec![99, 99, 99]] {
            let mut c = SegmentedComposition::new();
            let mut p = Pending::default();
            type_str(&mut c, &mut p, "nihaoshijie");
            let (id, revision, _) = p.0.last().cloned().unwrap();
            let texts: Vec<String> = ["你好世界", "你好视界", "你好世界啊"].map(String::from).to_vec();
            assert!(c.resolved(id, revision, Resolution { snapshot: 1, texts, consumed: consumed.clone() }));
            let effects = c.select_in_page(2).unwrap();
            assert!(effects.is_empty(), "{consumed:?}");
            assert_eq!(c.segments().len(), 1, "{consumed:?}");
        }
    }

    #[test]
    fn a_later_update_keeps_a_chosen_prefix_candidate_by_text_and_length() {
        let (mut c, _) = prefix_segment(false);
        assert!(c.highlight_next()); // 你好 / 5 (consumes 5 letters)
        let (id, revision) = (c.segments()[0].id(), c.segments()[0].revision());
        // The new results still contain it: it follows, together with its consumed length.
        let texts = ["你好世界", "你好世界啊", "你好"].map(String::from).to_vec();
        assert!(c.resolved(id, revision, Resolution { snapshot: 2, texts, consumed: vec![11, 11, 5] }));
        assert_eq!((c.segments()[0].chosen(), c.segments()[0].chosen_consumed()), (2, 5));
        // The new results do not contain it: it is inserted back at its original position, the length is kept, and the display still shows the letters it did not consume.
        let texts = vec!["你好世界".to_string()];
        assert!(c.resolved(id, revision, Resolution { snapshot: 3, texts, consumed: vec![11] }));
        assert_eq!((c.segments()[0].chosen(), c.segments()[0].chosen_consumed()), (1, 5));
        assert_eq!(c.segments()[0].display(), "你好shijie");
    }

    #[test]
    fn candidates_with_fewer_characters_than_syllables_are_read_as_prefixes_when_nothing_was_reported() {
        let mut c = SegmentedComposition::new();
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihaoshijie");
        let (id, revision, _) = p.0.last().cloned().unwrap();
        // The backend did not report consumed letter counts (consumed is empty): 你好 has only 2 characters, while nihaoshijie has at least 4 syllables, so it cannot consume all the letters.
        let texts = ["你好世界", "你好", "你", "Hello", "你好世界啊"].map(String::from).to_vec();
        assert!(c.resolved(id, revision, Resolution { snapshot: 1, texts, ..Default::default() }));
        let r = c.segments()[0].resolution().unwrap();
        assert_eq!(r.consumed, vec![11, 5, 2, 11, 11], "English and longer predictions are left alone");
        let effects = c.select_in_page(1).unwrap();
        assert_eq!(resolve_letters(&effects), vec!["shijie"]);
        assert_eq!(c.segments()[0].display(), "你好");
    }

    #[test]
    fn an_unfinished_syllable_or_initials_are_never_guessed_as_prefixes() {
        for letters in ["nihaosh", "nhsj"] {
            let mut c = SegmentedComposition::new();
            let mut p = Pending::default();
            type_str(&mut c, &mut p, letters);
            let (id, revision, _) = p.0.last().cloned().unwrap();
            let texts = vec!["你好".to_string()];
            assert!(c.resolved(id, revision, Resolution { snapshot: 1, texts, ..Default::default() }));
            assert!(!c.segments()[0].is_partial(), "{letters}");
        }
    }

    // Double pinyin (ADR 0063, P1 step 2): the same chunker with flypy keys. The candidate of the sentence comes from a fake
    // engine that knows its full pinyin; other letters are looked up as the full pinyin they stand for.

    const SENTENCE_PINYIN: &str = "womenmingtianqutushuguanxuexi";
    const SENTENCE: &str = "我们明天去图书馆学习";

    /// The full-pinyin letters a keystroke sequence stands for: the pinyin of its complete syllables, joined.
    fn expand(scheme: &pinshuo_scheme::Scheme, keys: &str) -> String {
        pinshuo_scheme::parse(scheme, keys)
            .into_iter()
            .filter_map(|piece| match piece {
                pinshuo_scheme::Piece::Syllable { pinyin, .. } => Some(pinyin),
                _ => None,
            })
            .collect()
    }

    /// Answers every queued request. With `scheme`, the letters are keystrokes of it. Returns how many were adopted.
    fn answer_expanded(
        c: &mut SegmentedComposition,
        p: &mut Pending,
        scheme: Option<pinshuo_scheme::Scheme>,
    ) -> usize {
        let mut used = 0;
        for (id, revision, letters) in std::mem::take(&mut p.0) {
            let pinyin = match &scheme {
                None => letters.clone(),
                Some(s) => expand(s, &letters),
            };
            let texts = if pinyin == SENTENCE_PINYIN {
                vec![SENTENCE.to_owned()]
            } else {
                lookup(&pinyin)
            };
            if c.resolved(
                id,
                revision,
                Resolution {
                    snapshot: 1,
                    texts,
                    ..Default::default()
                },
            ) {
                used += 1;
            }
        }
        used
    }

    /// Flypy keys of the sentence, one run of keys per syllable (from the generated table).
    fn sentence_keys() -> String {
        [
            "wo", "men", "ming", "tian", "qu", "tu", "shu", "guan", "xue", "xi",
        ]
        .iter()
        .map(|s| {
            pinshuo_scheme::FLYPY
                .keys_of(s)
                .expect("flypy types every syllable")
        })
        .collect()
    }

    #[test]
    fn flypy_keys_chunk_the_sentence_into_the_same_characters_as_full_pinyin() {
        let mut full = SegmentedComposition::new();
        full.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut full, &mut p, SENTENCE_PINYIN);
        assert_eq!(answer_expanded(&mut full, &mut p, None), 1);

        let mut keys = SegmentedComposition::with_keys(KeyScheme::Double(pinshuo_scheme::FLYPY));
        keys.set_auto_chunk(true);
        let mut q = Pending::default();
        type_str(&mut keys, &mut q, &sentence_keys());
        assert_eq!(
            answer_expanded(&mut keys, &mut q, Some(pinshuo_scheme::FLYPY)),
            1
        );

        let full_chips = chips(&full);
        assert_eq!(
            full_chips.len(),
            10,
            "one chip per character of an aligned sentence"
        );
        assert_eq!(chips(&keys), full_chips);
        assert_eq!(keys.view().chips.len(), 10);
    }

    #[test]
    fn backspace_removes_one_key_and_the_segment_shows_the_rest_spaced() {
        let mut c = SegmentedComposition::with_keys(KeyScheme::Double(pinshuo_scheme::FLYPY));
        c.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihc");
        assert_eq!(
            answer_expanded(&mut c, &mut p, Some(pinshuo_scheme::FLYPY)),
            1
        );
        assert_eq!(
            chips(&c).len(),
            2,
            "你好 is two characters on two syllables"
        );

        let rest = p.take(c.backspace());
        assert!(rest.is_empty());
        assert_eq!(
            c.segments()[0].letters(),
            "nih",
            "one key, not one syllable"
        );
        assert_eq!(
            chips(&c)[0].0,
            "ni h",
            "pending: the complete syllable and the half-typed key"
        );
    }

    #[test]
    fn a_half_typed_last_syllable_keeps_the_segment_as_one_block() {
        let mut c = SegmentedComposition::with_keys(KeyScheme::Double(pinshuo_scheme::FLYPY));
        c.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihch");
        // `ni`, `hc` and a half-typed `h`: the letters do not align with the two characters, so there is no per-character chip.
        assert_eq!(
            answer_expanded(&mut c, &mut p, Some(pinshuo_scheme::FLYPY)),
            1
        );
        assert_eq!(c.segments()[0].letters(), "nihch");
        assert_eq!(chips(&c).len(), 1);
    }

    #[test]
    fn ctrl_arrow_segment_jumps_work_on_double_pinyin_segments() {
        let mut c = SegmentedComposition::with_keys(KeyScheme::Double(pinshuo_scheme::FLYPY));
        c.set_auto_chunk(true);
        let mut p = Pending::default();
        type_str(&mut c, &mut p, "nihc nihc");
        assert_eq!(c.segments().len(), 2);
        assert_eq!(c.cursor().segment, 1);
        assert!(c.prev_segment());
        assert_eq!(c.cursor().segment, 0);
        assert!(c.next_segment());
        assert_eq!(c.cursor().segment, 1);
    }
}
